//! An in-memory index of every file and folder *name* under a set of root
//! folders, so "search the whole drive" answers while the user is typing
//! instead of walking the disk again for every query.
//!
//! The index is sized for millions of entries, which rules out one `PathBuf`
//! per entry (a typical path is around 100 bytes plus an allocation). Each
//! entry is a 12-byte record instead: where its name sits in one shared byte
//! buffer, which entry is its parent folder, and a few flags. A full path is
//! only put together for the handful of entries a search returns, by walking
//! up through the parents.
//!
//! One rule holds everywhere and several routines lean on it: **a folder
//! always sits before everything inside it**. That lets "find this path" and
//! "drop this folder and all below it" each be a single pass from front to
//! back, with no per-folder child lists to store.
//!
//! The index can be kept in a file between runs (`build_kept`). The first
//! search after starting then answers from what the last run knew, while a
//! fresh scan of the disks runs behind it and takes its place when done.

// Nothing in the UI calls this module yet; without this every public item
// would be reported as unused. Remove once it is wired in.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use ignore::{DirEntry, ParallelVisitor, ParallelVisitorBuilder, WalkBuilder, WalkState};
use rayon::prelude::*;

/// "No parent": used by roots, and by entries whose folder could not be found.
const NONE: u32 = u32::MAX;

const F_DIR: u8 = 1;
/// Removed. Entries are never taken out of the list (that would shift every
/// index after them and break the parent links); they are only marked, and
/// the space comes back at the next full build.
const F_GONE: u8 = 2;
/// One of the folders the scan started from. Its "name" is a whole path,
/// kept in `Data::roots`, and it is never offered as a search hit.
const F_ROOT: u8 = 4;

/// Search ranks, best first.
const RANK_EXACT: u8 = 0;
const RANK_PREFIX: u8 = 1;
const RANK_REST: u8 = 2;

/// How many entries one search task looks at before rayon may hand the next
/// stretch to another core.
const SEARCH_CHUNK: usize = 8192;

/// During a scan the caller is woken at most this often, so a progress
/// counter moves without the UI repainting for every file.
const WAKE_EVERY_MS: u64 = 150;

// ---------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------

/// Cheap to clone; all clones share one index.
#[derive(Clone)]
pub struct Index {
    inner: Arc<Inner>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    /// Never built.
    Empty,
    /// A scan is running; `seen` entries so far. Searches are answered
    /// meanwhile if there are older contents (`Index::built`).
    Building { seen: u64 },
    /// Ready to search.
    Ready { entries: u64, took: Duration },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Hit {
    pub path: PathBuf,
    pub is_dir: bool,
}

struct Inner {
    data: RwLock<Data>,
    /// True from `build` until the new contents are in place. Everything
    /// `status` needs is in atomics so that it never waits for a lock, however
    /// busy the scan or a search is.
    busy: AtomicBool,
    built: AtomicBool,
    seen: AtomicU64,
    entries: AtomicU64,
    took_nanos: AtomicU64,
    /// `Some` while a build is running. A scan of a whole drive takes seconds,
    /// and a file created in a folder the scan has already passed would be
    /// missing from the new contents; so changes reported meanwhile are also
    /// kept here and applied again, in order, once the new contents are in.
    pending: Mutex<Option<Vec<Change>>>,
    /// Held while the index file is written, so two scans that end close
    /// together do not write it at the same time.
    storing: Mutex<()>,
}

#[derive(Clone)]
enum Change {
    Created(PathBuf, bool),
    Removed(PathBuf),
}

impl Default for Index {
    fn default() -> Self {
        Self::new()
    }
}

impl Index {
    pub fn new() -> Self {
        Index {
            inner: Arc::new(Inner {
                data: RwLock::new(Data::default()),
                busy: AtomicBool::new(false),
                built: AtomicBool::new(false),
                seen: AtomicU64::new(0),
                entries: AtomicU64::new(0),
                took_nanos: AtomicU64::new(0),
                pending: Mutex::new(None),
                storing: Mutex::new(()),
            }),
        }
    }

    /// Starts scanning `roots` on background threads and returns immediately.
    /// Replaces the previous contents when the scan completes (searches during
    /// a rebuild keep using the old contents). `wake` is called a few times
    /// during the scan and once at the end (the UI uses it to repaint).
    /// Calling it while a scan is running does nothing.
    ///
    /// A root that is the same as, or inside, another root is dropped, so no
    /// file is listed twice. A root that does not exist is skipped.
    #[cfg(test)]
    pub fn build(&self, roots: Vec<PathBuf>, wake: impl Fn() + Send + Sync + 'static) {
        self.build_kept(roots, None, wake);
    }

    /// `build`, with the index kept in the file `store` between runs. If
    /// nothing has been scanned yet in this run and the file holds an index
    /// of the same roots, that is taken first (and `wake` called), so
    /// searches have something to answer from within a moment; the scan then
    /// runs as usual and its result is written to the file.
    pub fn build_kept(&self, roots: Vec<PathBuf>, store: Option<PathBuf>, wake: impl Fn() + Send + Sync + 'static) {
        if self.inner.busy.swap(true, Ordering::AcqRel) {
            return;
        }
        self.inner.seen.store(0, Ordering::Relaxed);
        *self.inner.pending.lock().unwrap() = Some(Vec::new());
        let inner = self.inner.clone();
        let spawned = std::thread::Builder::new()
            .name("indexer".into())
            .spawn(move || {
                if let Some(store) = &store
                    && !inner.built.load(Ordering::Acquire)
                    && inner.load(store, &roots)
                {
                    wake();
                }
                inner.run_build(&roots, &wake);
                if let Some(store) = &store {
                    // Best effort: without the file the next run simply scans first.
                    let _ = inner.save(store, &roots);
                }
            });
        if spawned.is_err() {
            // The system would not give us a thread: stay as we were.
            *self.inner.pending.lock().unwrap() = None;
            self.inner.busy.store(false, Ordering::Release);
        }
    }

    /// Never waits: reads a few atomics. While it says `Building`, `build`
    /// does nothing; once it says `Ready` (or `Empty`), `build` will start.
    pub fn status(&self) -> Status {
        let inner = &self.inner;
        if inner.busy.load(Ordering::Acquire) {
            Status::Building { seen: inner.seen.load(Ordering::Relaxed) }
        } else if inner.built.load(Ordering::Acquire) {
            Status::Ready {
                entries: inner.entries.load(Ordering::Relaxed),
                took: Duration::from_nanos(inner.took_nanos.load(Ordering::Relaxed)),
            }
        } else {
            Status::Empty
        }
    }

    /// True once a first scan has finished, so searches have something to look at
    /// (during a later rescan they keep answering from the previous contents).
    pub fn built(&self) -> bool {
        self.inner.built.load(Ordering::Acquire)
    }

    /// Names matching `query`, at most `limit`. Matching is on the final path
    /// component only, case-insensitive; a query containing `*` or `?` is a
    /// glob over the whole name, otherwise it is a substring. Several words
    /// separated by spaces must ALL appear in the name. Empty query -> empty.
    /// Order: exact name matches first, then names that start with the query,
    /// then the rest; ties by shorter full path.
    ///
    /// Every entry is checked on every call, spread over all cores; there is
    /// no prefix tree or similar because a substring can start anywhere in a
    /// name, and a plain scan of a few tens of megabytes takes milliseconds.
    pub fn search(&self, query: &str, limit: usize) -> Vec<Hit> {
        let Some(query) = Query::new(query) else { return Vec::new() };
        if limit == 0 {
            return Vec::new();
        }
        let data = self.inner.data.read().unwrap();
        let data = &*data;

        // A one-letter query can match most of the index, so each task only
        // holds on to its best candidates rather than every match.
        let trim_at = limit.saturating_mul(2).max(4096);
        let keep_best = |found: &mut Vec<Candidate>| {
            if found.len() > limit {
                found.select_nth_unstable(limit);
                found.truncate(limit);
            }
        };
        let mut best = data
            .entries
            .par_chunks(SEARCH_CHUNK)
            .enumerate()
            .fold(Vec::new, |mut found: Vec<Candidate>, (chunk_no, chunk)| {
                for (k, entry) in chunk.iter().enumerate() {
                    if entry.flags & (F_GONE | F_ROOT) != 0 {
                        continue;
                    }
                    if let Some(rank) = query.rank(data.name(entry)) {
                        let index = (chunk_no * SEARCH_CHUNK + k) as u32;
                        found.push((rank, data.path_len(index), index));
                        if found.len() >= trim_at {
                            keep_best(&mut found);
                        }
                    }
                }
                found
            })
            .reduce(Vec::new, |mut a, mut b| {
                if a.len() < b.len() {
                    std::mem::swap(&mut a, &mut b);
                }
                a.append(&mut b);
                if a.len() >= trim_at {
                    keep_best(&mut a);
                }
                a
            });
        best.sort_unstable();
        best.truncate(limit);
        best.iter()
            .map(|&(_, _, index)| Hit {
                path: data.path_of(index),
                is_dir: data.entries[index as usize].flags & F_DIR != 0,
            })
            .collect()
    }

    /// Keep the index current without a rescan (called from a file watcher).
    ///
    /// Ignored when the folder holding `path` is not in the index. Reporting
    /// a path that is already known is harmless. A new folder arrives empty:
    /// what is inside it has to be reported too.
    pub fn note_created(&self, path: &Path, is_dir: bool) {
        self.inner.note(Change::Created(path.to_path_buf(), is_dir));
    }

    /// Removes the entry and, for a folder, everything below it.
    pub fn note_removed(&self, path: &Path) {
        self.inner.note(Change::Removed(path.to_path_buf()));
    }

    /// An index filled with `count` made-up entries, for timing searches
    /// without touching the disk: one folder in five, twenty entries per
    /// folder, which gives paths about as deep as a real home folder.
    #[cfg(test)]
    fn synthetic(count: usize) -> Index {
        const STEMS: [&str; 8] =
            ["report", "IMG", "main", "Notes", "invoice", "holiday photo", "index", "README"];
        const EXTS: [&str; 6] = ["txt", "JPG", "rs", "md", "pdf", "png"];
        let mut data = Data::default();
        data.roots.push(PathBuf::from(if cfg!(windows) { "C:\\bench" } else { "/bench" }));
        data.entries.push(Entry { name_off: 0, parent: NONE, name_len: 0, flags: F_ROOT | F_DIR });
        let mut dirs: Vec<u32> = vec![0];
        let mut seed = 0x2545_F491_4F6C_DD1D_u64;
        for i in 1..=count {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            let is_dir = i % 5 == 0;
            let name = if is_dir {
                format!("folder_{i}")
            } else {
                let stem = STEMS[(seed % 8) as usize];
                let ext = EXTS[((seed >> 8) % 6) as usize];
                format!("{stem}_{:04}.{ext}", (seed >> 16) % 10_000)
            };
            let parent = dirs[(i - 1) / 20];
            if is_dir {
                dirs.push(data.entries.len() as u32);
            }
            data.append(parent, name.as_bytes(), is_dir);
        }
        let index = Index::new();
        index.inner.entries.store(data.live, Ordering::Relaxed);
        index.inner.built.store(true, Ordering::Release);
        *index.inner.data.write().unwrap() = data;
        index
    }
}

impl Inner {
    /// Takes the index kept in `store` if it is one of these `roots`.
    fn load(&self, store: &Path, roots: &[PathBuf]) -> bool {
        let Some(kept) = std::fs::read(store).ok().and_then(|bytes| Data::from_bytes(&bytes, roots)) else { return false };
        let mut data = self.data.write().unwrap();
        *data = kept;
        self.entries.store(data.live, Ordering::Relaxed);
        self.built.store(true, Ordering::Release);
        true
    }

    /// Writes the index to `store`: to a file beside it first, which then
    /// takes its place, so a half-written index is never left there.
    fn save(&self, store: &Path, roots: &[PathBuf]) -> std::io::Result<()> {
        let _one_at_a_time = self.storing.lock().unwrap_or_else(|e| e.into_inner());
        // Searches go on while this holds the lock for reading.
        let bytes = self.data.read().unwrap().to_bytes(roots);
        if let Some(folder) = store.parent() {
            std::fs::create_dir_all(folder)?;
        }
        let draft = store.with_extension("tmp");
        std::fs::write(&draft, bytes)?;
        std::fs::rename(&draft, store).inspect_err(|_| {
            let _ = std::fs::remove_file(&draft);
        })
    }

    /// The body of the background thread started by `build`.
    fn run_build(&self, roots: &[PathBuf], wake: &(dyn Fn() + Send + Sync)) {
        let started = Instant::now();
        // No lock is held while the disk is walked: searches carry on with
        // the old contents until the very end.
        let fresh = scan(roots, &self.seen, wake);
        let took = started.elapsed();
        let old = {
            let mut data = self.data.write().unwrap();
            let old = std::mem::replace(&mut *data, fresh);
            self.entries.store(data.live, Ordering::Relaxed);
            self.took_nanos.store(took.as_nanos().min(u64::MAX as u128) as u64, Ordering::Relaxed);
            self.built.store(true, Ordering::Release);
            old
        };
        // The old contents can be hundreds of megabytes; free them after the
        // lock is released so a waiting search is not held up by it.
        drop(old);

        // Apply again whatever changed on disk while the scan ran. Changes
        // that arrive during this loop are still queued (and applied here in
        // order), so the loop ends only when the queue is really empty.
        loop {
            let batch = {
                let mut pending = self.pending.lock().unwrap();
                match pending.as_mut() {
                    Some(queue) if !queue.is_empty() => std::mem::take(queue),
                    _ => {
                        *pending = None;
                        self.busy.store(false, Ordering::Release);
                        break;
                    }
                }
            };
            for change in &batch {
                self.apply(change);
            }
        }
        wake();
    }

    fn note(&self, change: Change) {
        if let Some(queue) = self.pending.lock().unwrap().as_mut() {
            queue.push(change.clone());
        }
        self.apply(&change);
    }

    /// Takes the write lock for one pass over the entries (a few milliseconds
    /// for millions of them). File changes are rare next to searches, so a
    /// path lookup table that would double the memory is not worth having.
    fn apply(&self, change: &Change) {
        let mut data = self.data.write().unwrap();
        let changed = match change {
            Change::Created(path, is_dir) => data.create(path, *is_dir),
            Change::Removed(path) => data.remove(path),
        };
        if changed {
            self.entries.store(data.live, Ordering::Relaxed);
        }
    }
}

// ---------------------------------------------------------------------------
// The stored index
// ---------------------------------------------------------------------------

/// One file or folder: 12 bytes, plus its name's bytes in `Data::names`.
#[derive(Clone, Copy)]
struct Entry {
    name_off: u32,
    /// Index of the folder this is in; always smaller than this entry's own.
    parent: u32,
    name_len: u16,
    flags: u8,
}

const _: () = assert!(std::mem::size_of::<Entry>() == 12);

#[derive(Default)]
struct Data {
    /// The folders the scan started from, as the caller gave them. Entry `i`
    /// is the root `roots[i]`: the roots are always the first entries.
    roots: Vec<PathBuf>,
    entries: Vec<Entry>,
    /// Every name, end to end, in the form the operating system gave it
    /// (UTF-8 for any name that is valid Unicode).
    names: Vec<u8>,
    /// Entries a search can return: not removed, not a root.
    live: u64,
}

/// What a search keeps per match: rank, length of the full path, entry index.
/// Sorting these tuples gives exactly the documented order.
type Candidate = (u8, u32, u32);

/// Where a path was found by `Data::locate`.
struct Located<'p> {
    /// The deepest entry on the way to the path that the index knows.
    at: u32,
    /// The components below `at` that it does not know (empty: found).
    missing: Vec<&'p OsStr>,
}

/// What the index file starts with; the digit changes with the layout.
const STORE_MARK: &[u8; 8] = b"BLITZIX1";

/// The roots as they are written into the index file.
fn store_roots(out: &mut Vec<u8>, roots: &[PathBuf]) {
    out.extend_from_slice(&(roots.len() as u32).to_le_bytes());
    for root in roots {
        let text = root.to_string_lossy();
        out.extend_from_slice(&(text.len() as u32).to_le_bytes());
        out.extend_from_slice(text.as_bytes());
    }
}

/// Reads from the front of `bytes`, which then starts behind what was read.
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, len: usize) -> Option<&'a [u8]> {
        let (head, rest) = self.0.split_at_checked(len)?;
        self.0 = rest;
        Some(head)
    }

    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }

    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }

    fn roots(&mut self) -> Option<Vec<String>> {
        let count = self.u32()?;
        (0..count).map(|_| {
            let len = self.u32()? as usize;
            String::from_utf8(self.take(len)?.to_vec()).ok()
        }).collect()
    }
}

impl Data {
    /// The index as the bytes of its file. `asked` are the folders the scan
    /// was started for, which is what a later run recognises the file by.
    fn to_bytes(&self, asked: &[PathBuf]) -> Vec<u8> {
        let mut out = Vec::with_capacity(64 + self.entries.len() * 12 + self.names.len());
        out.extend_from_slice(STORE_MARK);
        // Names are kept as this system writes them, so the file is for this system.
        out.push(cfg!(windows) as u8);
        store_roots(&mut out, &distinct_roots(asked));
        store_roots(&mut out, &self.roots);
        out.extend_from_slice(&self.live.to_le_bytes());
        out.extend_from_slice(&(self.entries.len() as u64).to_le_bytes());
        out.extend_from_slice(&(self.names.len() as u64).to_le_bytes());
        for entry in &self.entries {
            out.extend_from_slice(&entry.name_off.to_le_bytes());
            out.extend_from_slice(&entry.parent.to_le_bytes());
            out.extend_from_slice(&entry.name_len.to_le_bytes());
            out.extend_from_slice(&[entry.flags, 0]);
        }
        out.extend_from_slice(&self.names);
        out
    }

    /// The index in the bytes of a file written by `to_bytes` for the same
    /// folders. None for anything else, and for a file that is cut short or
    /// does not add up: everything the rest of the code relies on (a parent
    /// sits before its children, a name lies inside the name buffer, the
    /// roots come first) is checked here, once.
    fn from_bytes(bytes: &[u8], asked: &[PathBuf]) -> Option<Data> {
        let mut file = Reader(bytes);
        if file.take(8)? != STORE_MARK || file.take(1)? != [cfg!(windows) as u8] {
            return None;
        }
        let wanted: Vec<String> = distinct_roots(asked).iter().map(|root| root.to_string_lossy().into_owned()).collect();
        if file.roots()? != wanted {
            return None;
        }
        let roots: Vec<PathBuf> = file.roots()?.into_iter().map(PathBuf::from).collect();
        let live = file.u64()?;
        let count = usize::try_from(file.u64()?).ok()?;
        let names_len = usize::try_from(file.u64()?).ok()?;
        if count >= NONE as usize || names_len > u32::MAX as usize || file.0.len() != count.checked_mul(12)?.checked_add(names_len)? {
            return None;
        }
        let mut entries = Vec::with_capacity(count);
        for (i, raw) in file.take(count * 12)?.chunks_exact(12).enumerate() {
            let entry = Entry {
                name_off: u32::from_le_bytes(raw[0..4].try_into().ok()?),
                parent: u32::from_le_bytes(raw[4..8].try_into().ok()?),
                name_len: u16::from_le_bytes(raw[8..10].try_into().ok()?),
                flags: raw[10],
            };
            let is_root = entry.flags & F_ROOT != 0;
            let placed = if is_root { entry.parent == NONE } else { entry.parent == NONE || (entry.parent as usize) < i };
            if is_root != (i < roots.len()) || !placed || entry.name_off as usize + entry.name_len as usize > names_len {
                return None;
            }
            entries.push(entry);
        }
        if live > count as u64 {
            return None;
        }
        Some(Data { roots, entries, names: file.0.to_vec(), live })
    }

    fn name(&self, entry: &Entry) -> &[u8] {
        &self.names[entry.name_off as usize..][..entry.name_len as usize]
    }

    /// Length in bytes of the full path, without building it; only used to
    /// put shorter paths first.
    fn path_len(&self, mut index: u32) -> u32 {
        let mut len = 0u32;
        while let Some(entry) = self.entries.get(index as usize) {
            if entry.flags & F_ROOT != 0 {
                let root = self.roots[index as usize].as_os_str().as_encoded_bytes();
                // "C:\" and "/" already end in the separator counted above.
                let extra = root.last().is_some_and(|&b| std::path::is_separator(b as char));
                return len.saturating_add(root.len() as u32).saturating_sub(extra as u32);
            }
            len = len.saturating_add(entry.name_len as u32 + 1);
            index = entry.parent;
        }
        len
    }

    fn path_of(&self, index: u32) -> PathBuf {
        let mut chain = Vec::new();
        let mut at = index;
        let root = loop {
            let Some(entry) = self.entries.get(at as usize) else { return PathBuf::new() };
            if entry.flags & F_ROOT != 0 {
                break at;
            }
            chain.push(at);
            at = entry.parent;
        };
        let mut path = PathBuf::with_capacity(self.path_len(index) as usize + 1);
        path.push(&self.roots[root as usize]);
        for &i in chain.iter().rev() {
            push_name(&mut path, self.name(&self.entries[i as usize]));
        }
        path
    }

    /// Follows `path` down from its root, one pass over the entries. This
    /// works in a single pass because the entry for each further component
    /// can only sit after the folder it is in.
    fn locate<'p>(&self, path: &'p Path) -> Option<Located<'p>> {
        let (root, below) = self.roots.iter().enumerate().find_map(|(i, root)| {
            if self.entries[i].flags & F_GONE != 0 {
                return None;
            }
            strip_root(path, root).map(|rest| (i, rest))
        })?;
        let mut missing = Vec::new();
        for part in below.components() {
            match part {
                Component::Normal(name) => missing.push(name),
                Component::CurDir => {}
                _ => return None,
            }
        }
        let mut at = root as u32;
        let mut found = 0;
        if !missing.is_empty() {
            for (i, entry) in self.entries.iter().enumerate().skip(root + 1) {
                if entry.parent == at
                    && entry.flags & F_GONE == 0
                    && same_name(self.name(entry), missing[found])
                {
                    at = i as u32;
                    found += 1;
                    if found == missing.len() {
                        break;
                    }
                }
            }
        }
        missing.drain(..found);
        Some(Located { at, missing })
    }

    /// Adds an entry at the end, which keeps it after its parent. Returns
    /// false when the index is full (the 32-bit indexes have run out).
    fn append(&mut self, parent: u32, name: &[u8], is_dir: bool) -> bool {
        let (Ok(name_off), Ok(name_len)) =
            (u32::try_from(self.names.len()), u16::try_from(name.len()))
        else {
            return false;
        };
        if self.entries.len() >= (NONE - 1) as usize {
            return false;
        }
        self.names.extend_from_slice(name);
        let flags = if is_dir { F_DIR } else { 0 };
        self.entries.push(Entry { name_off, parent, name_len, flags });
        self.live += 1;
        true
    }

    /// Returns whether the number of searchable entries changed.
    fn create(&mut self, path: &Path, is_dir: bool) -> bool {
        let Some(found) = self.locate(path) else { return false };
        let name = match found.missing[..] {
            [name] => name,
            [] => {
                // Already known. If it turned from a folder into a file or
                // back, the old one must have gone without us being told.
                let known = self.entries[found.at as usize];
                if known.flags & F_ROOT != 0 || (known.flags & F_DIR != 0) == is_dir {
                    return false;
                }
                self.remove_at(found.at);
                let name = self.name(&known).to_vec();
                self.append(known.parent, &name, is_dir);
                return true;
            }
            // The folder it is in is not in the index.
            _ => return false,
        };
        if self.entries[found.at as usize].flags & F_DIR == 0 {
            return false;
        }
        self.append(found.at, name.as_encoded_bytes(), is_dir)
    }

    fn remove(&mut self, path: &Path) -> bool {
        match self.locate(path) {
            Some(found) if found.missing.is_empty() => {
                self.remove_at(found.at);
                true
            }
            _ => false,
        }
    }

    /// Marks an entry and everything below it as gone. Everything inside a
    /// removed folder is itself removed and sits after it, so one forward
    /// pass that asks "is my parent gone?" reaches the whole subtree.
    fn remove_at(&mut self, index: u32) {
        let first = index as usize;
        let was = self.entries[first].flags;
        if was & F_GONE != 0 {
            return;
        }
        self.entries[first].flags |= F_GONE;
        if was & F_ROOT == 0 {
            self.live -= 1;
        }
        if was & F_DIR == 0 {
            return;
        }
        for i in first + 1..self.entries.len() {
            let entry = self.entries[i];
            if entry.flags & F_GONE == 0
                && self.entries.get(entry.parent as usize).is_some_and(|p| p.flags & F_GONE != 0)
            {
                self.entries[i].flags |= F_GONE;
                self.live -= 1;
            }
        }
    }
}

/// Appends one stored name to a path, using the platform's separator.
#[cfg(unix)]
fn push_name(path: &mut PathBuf, name: &[u8]) {
    use std::os::unix::ffi::OsStrExt;
    path.push(OsStr::from_bytes(name));
}

/// Appends one stored name to a path, using the platform's separator.
/// (A Windows name that is not valid Unicode, which is next to unheard of,
/// comes back with the broken characters replaced.)
#[cfg(not(unix))]
fn push_name(path: &mut PathBuf, name: &[u8]) {
    path.push(&*String::from_utf8_lossy(name));
}

/// Whether two file names are the same file on this platform: Windows
/// ignores case, and a watcher may report a path in different case than the
/// scan saw it.
fn same_os(a: &OsStr, b: &OsStr) -> bool {
    if cfg!(windows) { a.eq_ignore_ascii_case(b) } else { a == b }
}

fn same_name(stored: &[u8], wanted: &OsStr) -> bool {
    let wanted = wanted.as_encoded_bytes();
    if cfg!(windows) { stored.eq_ignore_ascii_case(wanted) } else { stored == wanted }
}

/// The part of `path` below `root`, if it is at or below it. Compared
/// component by component so `/a/b` is not taken to be inside `/a/bc`.
fn strip_root<'p>(path: &'p Path, root: &Path) -> Option<&'p Path> {
    let mut rest = path.components();
    for wanted in root.components() {
        if !same_os(rest.next()?.as_os_str(), wanted.as_os_str()) {
            return None;
        }
    }
    Some(rest.as_path())
}

// ---------------------------------------------------------------------------
// Matching
// ---------------------------------------------------------------------------

/// A search query, prepared once so that checking a name allocates nothing.
struct Query {
    /// The whole query in lowercase: the glob pattern when `glob`, otherwise
    /// the words joined by single spaces (used to tell exact and prefix
    /// matches from the rest).
    whole: Vec<u8>,
    glob: bool,
    words: Vec<Vec<u8>>,
}

impl Query {
    /// `None` for a query with nothing in it.
    fn new(query: &str) -> Option<Query> {
        let lower = query.trim().to_lowercase();
        if lower.is_empty() {
            return None;
        }
        // A glob is one pattern for the whole name, spaces included, the same
        // as the quick filter in `fsx::Matcher`.
        if lower.contains(['*', '?']) {
            return Some(Query { whole: lower.into_bytes(), glob: true, words: Vec::new() });
        }
        let words: Vec<Vec<u8>> = lower.split_whitespace().map(|w| w.as_bytes().to_vec()).collect();
        Some(Query { whole: words.join(&b' '), glob: false, words })
    }

    /// How well `name` matches, or `None` when it does not.
    #[inline]
    fn rank(&self, name: &[u8]) -> Option<u8> {
        if name.is_ascii() {
            // Nearly every name: compared in place, folding A-Z as we go.
            self.rank_folded(name)
        } else {
            // Proper Unicode lowercasing needs a copy; rare enough to afford.
            self.rank_folded(String::from_utf8_lossy(name).to_lowercase().as_bytes())
        }
    }

    fn rank_folded(&self, name: &[u8]) -> Option<u8> {
        if self.glob {
            return glob_match(&self.whole, name).then_some(RANK_REST);
        }
        if !self.words.iter().all(|word| contains_fold(name, word)) {
            return None;
        }
        Some(if !starts_with_fold(name, &self.whole) {
            RANK_REST
        } else if name.len() == self.whole.len() {
            RANK_EXACT
        } else {
            RANK_PREFIX
        })
    }
}

#[inline]
fn starts_with_fold(hay: &[u8], lower: &[u8]) -> bool {
    hay.len() >= lower.len() && hay.iter().zip(lower).all(|(h, l)| h.to_ascii_lowercase() == *l)
}

/// Substring test; `needle` is lowercase, `hay` is folded on the fly.
#[inline]
fn contains_fold(hay: &[u8], needle: &[u8]) -> bool {
    let Some((&first, tail)) = needle.split_first() else { return true };
    if hay.len() < needle.len() {
        return false;
    }
    (0..=hay.len() - needle.len()).any(|at| {
        hay[at].to_ascii_lowercase() == first && starts_with_fold(&hay[at + 1..], tail)
    })
}

/// How many bytes the UTF-8 character starting with `lead` takes, so that
/// `?` stands for one character rather than one byte.
#[inline]
fn char_width(lead: u8) -> usize {
    match lead {
        0xC0..=0xDF => 2,
        0xE0..=0xEF => 3,
        0xF0..=0xFF => 4,
        _ => 1,
    }
}

/// Wildcard match over the whole of `text`: `*` is any run of characters,
/// `?` exactly one. `pat` is lowercase; `text` is folded on the fly. The
/// usual loop that remembers the last `*` and retries one character further
/// on, so it needs no recursion and no memory.
fn glob_match(pat: &[u8], text: &[u8]) -> bool {
    let (mut p, mut t) = (0, 0);
    let mut retry: Option<(usize, usize)> = None;
    while t < text.len() {
        if p < pat.len() && pat[p] == b'*' {
            retry = Some((p, t));
            p += 1;
        } else if p < pat.len() && pat[p] == b'?' {
            p += 1;
            t = (t + char_width(text[t])).min(text.len());
        } else if p < pat.len() && pat[p] == text[t].to_ascii_lowercase() {
            p += 1;
            t += 1;
        } else if let Some((star, from)) = retry {
            let from = (from + char_width(text[from])).min(text.len());
            retry = Some((star, from));
            p = star + 1;
            t = from;
        } else {
            return false;
        }
    }
    pat[p..].iter().all(|&b| b == b'*')
}

// ---------------------------------------------------------------------------
// Scanning
// ---------------------------------------------------------------------------

/// What one walker thread collected. Paths are stored once per *folder* the
/// thread saw children of, not once per entry; an entry only records which of
/// those folders it is in. That keeps the scan's working memory close to the
/// size of the finished index.
struct ThreadOut {
    /// Folders this thread saw entries of (and the roots it visited).
    parents: Vec<PathBuf>,
    recs: Vec<Rec>,
    names: Vec<u8>,
}

struct Rec {
    /// Index into the thread's `parents`. For a root (depth 0) that slot
    /// holds the root's own path instead.
    parent: u32,
    name_off: u32,
    name_len: u16,
    depth: u16,
    is_dir: bool,
}

impl ThreadOut {
    fn name(&self, rec: &Rec) -> &[u8] {
        &self.names[rec.name_off as usize..][..rec.name_len as usize]
    }
}

struct Shared<'a> {
    outs: Mutex<Vec<ThreadOut>>,
    seen: &'a AtomicU64,
    wake: &'a (dyn Fn() + Send + Sync),
    started: Instant,
    last_wake_ms: AtomicU64,
}

/// The per-thread half of the scan; hands its results over when dropped,
/// which is when the walker is done with the thread.
struct Collector<'a> {
    shared: &'a Shared<'a>,
    ids: HashMap<PathBuf, u32>,
    /// The folder of the entry before this one. A thread mostly works
    /// through one folder at a time, so this saves hashing a whole path for
    /// nearly every entry.
    last: Option<(PathBuf, u32)>,
    recs: Vec<Rec>,
    names: Vec<u8>,
}

impl Collector<'_> {
    fn parent_id(&mut self, parent: &Path) -> u32 {
        if let Some((path, id)) = &self.last {
            if path.as_os_str() == parent.as_os_str() {
                return *id;
            }
        }
        let id = match self.ids.get(parent) {
            Some(&id) => id,
            None => {
                let id = self.ids.len() as u32;
                self.ids.insert(parent.to_path_buf(), id);
                id
            }
        };
        self.last = Some((parent.to_path_buf(), id));
        id
    }
}

impl ParallelVisitor for Collector<'_> {
    fn visit(&mut self, entry: Result<DirEntry, ignore::Error>) -> WalkState {
        // An error is a folder we may not read, or something that vanished
        // while we were looking: carry on without it.
        let Ok(entry) = entry else { return WalkState::Continue };
        // The type comes with the folder listing, so no file is opened or
        // stat-ed here; that is most of what makes the scan fast.
        let is_dir = entry.file_type().is_some_and(|t| is_dir_type(&t));
        if entry.depth() == 0 {
            let parent = self.parent_id(entry.path());
            self.recs.push(Rec { parent, name_off: 0, name_len: 0, depth: 0, is_dir });
            return WalkState::Continue;
        }
        let name = entry.file_name().as_encoded_bytes();
        let (Some(parent), Ok(name_off), Ok(name_len), Ok(depth)) = (
            entry.path().parent(),
            u32::try_from(self.names.len()),
            u16::try_from(name.len()),
            u16::try_from(entry.depth()),
        ) else {
            // Does not fit the compact record (cannot happen with real file
            // systems). Skip it and, for a folder, what is inside.
            return WalkState::Skip;
        };
        let parent = self.parent_id(parent);
        self.names.extend_from_slice(name);
        self.recs.push(Rec { parent, name_off, name_len, depth, is_dir });

        let seen = self.shared.seen.fetch_add(1, Ordering::Relaxed) + 1;
        if seen % 4096 == 0 {
            self.shared.wake_now_and_then();
        }
        WalkState::Continue
    }
}

impl Drop for Collector<'_> {
    fn drop(&mut self) {
        let mut parents = vec![PathBuf::new(); self.ids.len()];
        for (path, id) in self.ids.drain() {
            parents[id as usize] = path;
        }
        let out = ThreadOut {
            parents,
            recs: std::mem::take(&mut self.recs),
            names: std::mem::take(&mut self.names),
        };
        self.shared.outs.lock().unwrap().push(out);
    }
}

impl Shared<'_> {
    fn wake_now_and_then(&self) {
        let now = self.started.elapsed().as_millis() as u64;
        let last = self.last_wake_ms.load(Ordering::Relaxed);
        if now >= last + WAKE_EVERY_MS
            && self
                .last_wake_ms
                .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
        {
            (self.wake)();
        }
    }
}

struct Spawner<'a>(&'a Shared<'a>);

impl<'a> ParallelVisitorBuilder<'a> for Spawner<'a> {
    fn build(&mut self) -> Box<dyn ParallelVisitor + 'a> {
        Box::new(Collector {
            shared: self.0,
            ids: HashMap::new(),
            last: None,
            recs: Vec::new(),
            names: Vec::new(),
        })
    }
}

/// Folders count as folders, and so do Windows junctions and folder links:
/// they are not walked into (links are never followed), but opening one from
/// a search hit should still behave like opening a folder.
fn is_dir_type(kind: &std::fs::FileType) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileTypeExt;
        kind.is_dir() || kind.is_symlink_dir()
    }
    #[cfg(not(windows))]
    {
        kind.is_dir()
    }
}

/// Drops roots that are the same as, or inside, another root: the outer
/// scan already covers them, and walking them twice would list files twice.
fn distinct_roots(roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut keep: Vec<PathBuf> = Vec::new();
    for root in roots {
        if root.as_os_str().is_empty() || keep.iter().any(|k| strip_root(root, k).is_some()) {
            continue;
        }
        keep.retain(|k| strip_root(k, root).is_none());
        keep.push(root.clone());
    }
    keep
}

/// Mount points whose contents stay out of the index (see `scan`). A mount
/// that is itself one of the roots is always walked: the user asked for it.
#[cfg(unix)]
fn skipped_mounts(roots: &[PathBuf]) -> std::collections::HashSet<PathBuf> {
    const VIRTUAL: [&str; 4] = ["/proc", "/sys", "/dev", "/run"];
    // File systems that are not a local disk: kernel views, network shares,
    // Windows drives seen from WSL, read-only package images.
    const NOT_LOCAL: [&str; 30] = [
        "proc", "sysfs", "devtmpfs", "devpts", "cgroup", "cgroup2", "securityfs", "debugfs", "tracefs", "pstore",
        "bpf", "configfs", "fusectl", "hugetlbfs", "mqueue", "binfmt_misc", "autofs", "efivarfs", "rpc_pipefs", "nsfs",
        "9p", "drvfs", "cifs", "smb3", "nfs", "nfs4", "afs", "ceph", "squashfs", "overlay",
    ];
    let mut skip: std::collections::HashSet<PathBuf> = VIRTUAL.iter().map(PathBuf::from).collect();
    if let Ok(mounts) = std::fs::read_to_string("/proc/self/mounts") {
        for line in mounts.lines() {
            let mut fields = line.split(' ');
            let (Some(_device), Some(point), Some(kind)) = (fields.next(), fields.next(), fields.next()) else { continue };
            let remote_fuse = kind.starts_with("fuse.") && ["sshfs", "gvfsd", "rclone", "s3fs", "davfs"].iter().any(|k| kind.contains(k));
            if NOT_LOCAL.contains(&kind) || remote_fuse || (kind == "tmpfs" && point != "/tmp") {
                // Spaces and the like are written as octal escapes in this file.
                let point = point.replace("\\040", " ").replace("\\011", "\t").replace("\\134", "\\");
                skip.insert(PathBuf::from(point));
            }
        }
    }
    skip.retain(|point| point != Path::new("/") && !roots.iter().any(|root| root == point));
    skip
}

/// Walks the roots on several threads and returns the finished index.
fn scan(roots: &[PathBuf], seen: &AtomicU64, wake: &(dyn Fn() + Send + Sync)) -> Data {
    let roots = distinct_roots(roots);
    let Some((first, more)) = roots.split_first() else { return Data::default() };
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).min(16);
    let mut walk = WalkBuilder::new(first);
    for root in more {
        walk.add(root);
    }
    // Every file counts here: no .gitignore rules, no skipping hidden files.
    walk.standard_filters(false).hidden(false).follow_links(false).threads(threads);
    #[cfg(unix)]
    {
        // Left out: the kernel's make-believe trees (huge, always changing,
        // nothing a user searches for) and mounts that are not this
        // computer's own disks, such as network shares or the Windows drives
        // inside WSL, which are far too slow to walk. The folders themselves
        // are still listed; only what is inside them is skipped.
        let skip = skipped_mounts(&roots);
        if !skip.is_empty() {
            // Only entries near the top can sit directly inside a mount point,
            // so the millions of deeper ones never pay for the lookup.
            let deepest = skip.iter().map(|p| p.components().count()).max().unwrap_or(0);
            walk.filter_entry(move |entry| {
                entry.depth() > deepest || !entry.path().parent().is_some_and(|p| skip.contains(p))
            });
        }
    }
    let shared = Shared {
        outs: Mutex::new(Vec::new()),
        seen,
        wake,
        started: Instant::now(),
        last_wake_ms: AtomicU64::new(0),
    };
    walk.build_parallel().visit(&mut Spawner(&shared));
    merge(shared.outs.into_inner().unwrap())
}

/// Calls `f(thread, record, entry index, name offset)` for every record that
/// has a place in the final index. Entries are laid out by depth (all roots,
/// then everything one level down, and so on), which is what puts every
/// folder before its contents. `starts` holds, per depth, the first entry
/// index and name offset; calling this twice visits the records in the same
/// order and so hands out the same places.
fn for_each_placed(
    outs: &[ThreadOut],
    starts: &[(u32, u32)],
    mut f: impl FnMut(usize, &Rec, u32, u32),
) {
    let mut next = starts.to_vec();
    for (thread, out) in outs.iter().enumerate() {
        for rec in &out.recs {
            // Deeper than `starts` goes: left out because the index is full.
            let Some(slot) = next.get_mut(rec.depth as usize) else { continue };
            f(thread, rec, slot.0, slot.1);
            slot.0 += 1;
            slot.1 += rec.name_len as u32;
        }
    }
}

/// Turns what the threads collected into the compact index: gives every
/// entry its place, then swaps each "parent path" for the parent's index.
fn merge(outs: Vec<ThreadOut>) -> Data {
    // How much there is at each depth, to know where each depth starts.
    let mut sizes: Vec<(u64, u64)> = Vec::new();
    for rec in outs.iter().flat_map(|o| &o.recs) {
        let depth = rec.depth as usize;
        if sizes.len() <= depth {
            sizes.resize(depth + 1, (0, 0));
        }
        sizes[depth].0 += 1;
        sizes[depth].1 += rec.name_len as u64;
    }
    // Indexes and offsets are 32-bit. If a scan ever found more than fits,
    // the deepest levels are left out, which keeps the rest a complete tree.
    let mut starts: Vec<(u32, u32)> = Vec::new();
    let (mut total, mut total_bytes) = (0u64, 0u64);
    for &(count, bytes) in &sizes {
        if total + count >= NONE as u64 || total_bytes + bytes > u32::MAX as u64 {
            break;
        }
        starts.push((total as u32, total_bytes as u32));
        total += count;
        total_bytes += bytes;
    }

    // Which entry is each folder that has something in it? Only those paths
    // are needed, and they are borrowed from the threads' lists, so nothing
    // is allocated per folder here.
    let mut folder_index: HashMap<&Path, u32> = HashMap::new();
    for out in &outs {
        for parent in &out.parents {
            folder_index.insert(parent.as_path(), NONE);
        }
    }
    let mut path = PathBuf::new();
    for_each_placed(&outs, &starts, |thread, rec, index, _| {
        if !rec.is_dir {
            return;
        }
        let out = &outs[thread];
        path.clear();
        path.push(&out.parents[rec.parent as usize]);
        if rec.depth > 0 {
            push_name(&mut path, out.name(rec));
        }
        if let Some(slot) = folder_index.get_mut(path.as_path()) {
            *slot = index;
        }
    });
    let parent_index: Vec<Vec<u32>> = outs
        .iter()
        .map(|out| {
            out.parents.iter().map(|p| folder_index.get(p.as_path()).copied().unwrap_or(NONE)).collect()
        })
        .collect();

    let gone = Entry { name_off: 0, parent: NONE, name_len: 0, flags: F_GONE };
    let mut entries = vec![gone; total as usize];
    let mut names = vec![0u8; total_bytes as usize];
    let mut roots = vec![PathBuf::new(); sizes.first().map_or(0, |s| s.0 as usize).min(entries.len())];
    for_each_placed(&outs, &starts, |thread, rec, index, name_off| {
        let out = &outs[thread];
        let mut flags = if rec.is_dir { F_DIR } else { 0 };
        let mut parent = NONE;
        if rec.depth == 0 {
            flags |= F_ROOT;
            roots[index as usize] = out.parents[rec.parent as usize].clone();
        } else {
            parent = parent_index[thread][rec.parent as usize];
            if parent == NONE {
                // Its folder was not found (say, renamed mid-scan).
                flags |= F_GONE;
            }
            names[name_off as usize..][..rec.name_len as usize].copy_from_slice(out.name(rec));
        }
        entries[index as usize] = Entry { name_off, parent, name_len: rec.name_len, flags };
    });

    // Whatever sits below a missing folder is unreachable too.
    let mut live = 0u64;
    for i in 0..entries.len() {
        let entry = entries[i];
        if entry.flags & F_GONE == 0
            && entries.get(entry.parent as usize).is_some_and(|p| p.flags & F_GONE != 0)
        {
            entries[i].flags |= F_GONE;
        }
        if entries[i].flags & (F_GONE | F_ROOT) == 0 {
            live += 1;
        }
    }
    Data { roots, entries, names, live }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::AtomicUsize;

    /// A folder tree on disk that is deleted again when the test ends.
    struct Tree {
        root: PathBuf,
    }

    impl Tree {
        /// `items` use `/`; one ending in `/` is a folder, the rest are files.
        fn new(tag: &str, items: &[&str]) -> Tree {
            let root = std::env::temp_dir()
                .join(format!("blitz-index-test-{}-{tag}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(&root).unwrap();
            let tree = Tree { root };
            for item in items {
                tree.add(item);
            }
            tree
        }

        fn path(&self, item: &str) -> PathBuf {
            item.split('/').filter(|p| !p.is_empty()).fold(self.root.clone(), |p, part| p.join(part))
        }

        fn add(&self, item: &str) {
            let path = self.path(item);
            if item.ends_with('/') {
                fs::create_dir_all(&path).unwrap();
            } else {
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(&path, b"x").unwrap();
            }
        }
    }

    impl Drop for Tree {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    /// 6 folders and 11 files.
    const ITEMS: &[&str] = &[
        "docs/Report.txt",
        "docs/report-2024 final.txt",
        "docs/notes.md",
        "src/main.rs",
        "src/index.rs",
        "src/deep/nested/main_window.rs",
        "photos/IMG_0001.JPG",
        "photos/IMG_0002.jpg",
        "photos/Ärger.png",
        "report/summary.txt",
        "my report.txt",
    ];
    const ITEM_COUNT: u64 = 17;

    fn wait_ready(index: &Index) -> u64 {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            if let Status::Ready { entries, .. } = index.status() {
                return entries;
            }
            assert!(Instant::now() < deadline, "the index was not ready in time");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn built(tree: &Tree) -> Index {
        let index = Index::new();
        index.build(vec![tree.root.clone()], || {});
        wait_ready(&index);
        index
    }

    #[test]
    fn the_index_is_kept_between_runs() {
        let tree = Tree::new("kept", &["docs/", "docs/report.txt", "docs/deep/", "docs/deep/photo.jpg", "notes.md"]);
        let store = std::env::temp_dir().join(format!("blitz-index-test-{}-kept.bin", std::process::id()));
        let _ = fs::remove_file(&store);
        let roots = vec![tree.root.clone()];

        // The first run scans, and leaves the file behind.
        let first = Index::new();
        first.build_kept(roots.clone(), Some(store.clone()), || {});
        let entries = wait_ready(&first);
        let deadline = Instant::now() + Duration::from_secs(30);
        while !store.exists() {
            assert!(Instant::now() < deadline, "the index file was not written");
            std::thread::sleep(Duration::from_millis(2));
        }
        // (The file appears under its name only when it is complete.)
        let bytes = fs::read(&store).unwrap();

        // The next run has all of it without scanning anything.
        let second = Index::new();
        assert!(second.inner.load(&store, &roots));
        assert!(second.built());
        assert_eq!(second.inner.entries.load(Ordering::Relaxed), entries);
        assert_eq!(names(&second, "photo"), ["photo.jpg"]);
        assert_eq!(second.search("report", 10)[0].path, tree.path("docs/report.txt"));
        assert_eq!(sorted(names(&second, "o")), sorted(names(&first, "o")));
        // What changes afterwards is taken in as usual.
        tree.add("docs/deep/later.txt");
        second.note_created(&tree.path("docs/deep/later.txt"), false);
        assert_eq!(names(&second, "later"), ["later.txt"]);

        // A file made for other folders is not taken, nor one that is damaged.
        let other = Index::new();
        assert!(!other.inner.load(&store, &[tree.path("docs")]));
        assert!(!other.built());
        assert!(Data::from_bytes(&bytes[..bytes.len() - 1], &roots).is_none());
        assert!(Data::from_bytes(&bytes[..40], &roots).is_none());
        assert!(Data::from_bytes(b"something else entirely", &roots).is_none());
        let mut wrong = bytes.clone();
        // An entry that names a parent behind itself would send a search in circles.
        let entries_at = bytes.len() - first.inner.data.read().unwrap().names.len() - first.inner.data.read().unwrap().entries.len() * 12;
        wrong[entries_at + 12 + 4..entries_at + 12 + 8].copy_from_slice(&7u32.to_le_bytes());
        assert!(Data::from_bytes(&wrong, &roots).is_none());
        let _ = fs::remove_file(&store);
    }

    /// The file names found, in the order returned.
    fn names(index: &Index, query: &str) -> Vec<String> {
        index
            .search(query, 100)
            .iter()
            .map(|hit| hit.path.file_name().unwrap().to_string_lossy().into_owned())
            .collect()
    }

    fn sorted(mut names: Vec<String>) -> Vec<String> {
        names.sort();
        names
    }

    #[test]
    fn empty_index_finds_nothing() {
        let index = Index::new();
        assert_eq!(index.status(), Status::Empty);
        assert!(index.search("main", 10).is_empty());
        assert!(index.search("*", 10).is_empty());
        // Changes reported before any build have nowhere to go.
        index.note_created(Path::new("somewhere"), false);
        index.note_removed(Path::new("somewhere"));
        assert_eq!(index.status(), Status::Empty);
    }

    #[test]
    fn builds_and_reports_status() {
        let tree = Tree::new("build", ITEMS);
        let index = Index::new();
        let wakes = Arc::new(AtomicUsize::new(0));
        let counter = wakes.clone();
        index.build(vec![tree.root.clone()], move || {
            counter.fetch_add(1, Ordering::Relaxed);
        });
        // `build` has only started the scan, or it would say Ready or Empty.
        assert!(!matches!(index.status(), Status::Empty));
        assert_eq!(wait_ready(&index), ITEM_COUNT);
        // The last wake comes just after the status turns Ready.
        let deadline = Instant::now() + Duration::from_secs(10);
        while wakes.load(Ordering::Relaxed) == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(wakes.load(Ordering::Relaxed) >= 1);

        // Clones share the index; hits carry real paths and the right kind.
        let hits = index.clone().search("main.rs", 10);
        assert_eq!(hits, vec![Hit { path: tree.path("src/main.rs"), is_dir: false }]);
        assert!(hits[0].path.is_file());
        let hits = index.search("nested", 10);
        assert_eq!(hits, vec![Hit { path: tree.path("src/deep/nested"), is_dir: true }]);
    }

    #[test]
    fn substring_words_case_and_glob() {
        let tree = Tree::new("match", ITEMS);
        let index = built(&tree);

        // Substring, on the name only: "src" and "deep" are in the paths of
        // several files, but only the folders are called that.
        assert_eq!(sorted(names(&index, "main")), ["main.rs", "main_window.rs"]);
        assert_eq!(names(&index, "src"), ["src"]);
        assert_eq!(names(&index, "deep"), ["deep"]);
        // The root folder's own name (it contains "blitz") is not a hit.
        assert!(names(&index, "blitz").is_empty());
        assert!(names(&index, "no such thing").is_empty());

        // Case does not matter, either way round, also beyond ASCII.
        assert_eq!(sorted(names(&index, "img_")), ["IMG_0001.JPG", "IMG_0002.jpg"]);
        assert_eq!(names(&index, "REPORT.TXT").len(), 2);
        assert_eq!(names(&index, "ärger"), ["Ärger.png"]);
        assert_eq!(names(&index, "ÄRGER"), ["Ärger.png"]);

        // All the words, in any order.
        assert_eq!(names(&index, "final report"), ["report-2024 final.txt"]);
        assert_eq!(names(&index, "  2024   REPORT "), ["report-2024 final.txt"]);
        assert!(names(&index, "report missing").is_empty());

        // Globs cover the whole name.
        assert_eq!(sorted(names(&index, "*.rs")), ["index.rs", "main.rs", "main_window.rs"]);
        assert_eq!(sorted(names(&index, "*.RS")), ["index.rs", "main.rs", "main_window.rs"]);
        assert_eq!(sorted(names(&index, "img_000?.jp*")), ["IMG_0001.JPG", "IMG_0002.jpg"]);
        assert_eq!(names(&index, "main*"), ["main.rs", "main_window.rs"]);
        assert_eq!(names(&index, "?rger.png"), ["Ärger.png"]);
        assert!(names(&index, "main").len() == 2 && names(&index, "mai?").is_empty());

        // Nothing to look for, nothing found.
        assert!(index.search("", 10).is_empty());
        assert!(index.search("   ", 10).is_empty());
    }

    #[test]
    fn order_and_limit() {
        let tree = Tree::new("order", ITEMS);
        let index = built(&tree);

        // Exact name, then names starting with the query (shorter path
        // first), then the rest.
        let hits = index.search("report", 10);
        let found: Vec<_> = hits.iter().map(|h| h.path.clone()).collect();
        assert_eq!(
            found,
            [
                tree.path("report"),
                tree.path("docs/Report.txt"),
                tree.path("docs/report-2024 final.txt"),
                tree.path("my report.txt"),
            ]
        );
        assert!(hits[0].is_dir && !hits[1].is_dir);

        // The limit keeps the best ones, not just any.
        assert_eq!(index.search("report", 2), hits[..2]);
        assert_eq!(index.search("report", 1), hits[..1]);
        assert!(index.search("report", 0).is_empty());
        assert_eq!(index.search("*", 5).len(), 5);
        assert_eq!(index.search("*", usize::MAX).len() as u64, ITEM_COUNT);
    }

    #[test]
    fn created_entries_are_found() {
        let tree = Tree::new("created", ITEMS);
        let index = built(&tree);

        index.note_created(&tree.path("src/fresh.rs"), false);
        assert_eq!(index.search("fresh", 10), [Hit { path: tree.path("src/fresh.rs"), is_dir: false }]);
        assert_eq!(wait_ready(&index), ITEM_COUNT + 1);

        // Told twice: still there once.
        index.note_created(&tree.path("src/fresh.rs"), false);
        assert_eq!(index.search("fresh", 10).len(), 1);

        // A new folder, then something in it; also directly in the root.
        index.note_created(&tree.path("src/extra"), true);
        index.note_created(&tree.path("src/extra/inside.txt"), false);
        index.note_created(&tree.path("top.txt"), false);
        assert_eq!(index.search("extra", 10), [Hit { path: tree.path("src/extra"), is_dir: true }]);
        assert_eq!(index.search("inside", 10)[0].path, tree.path("src/extra/inside.txt"));
        assert_eq!(index.search("top.txt", 10)[0].path, tree.path("top.txt"));

        // Not in a folder we know, in a file rather than a folder, or
        // outside the roots altogether: ignored.
        index.note_created(&tree.path("nowhere/lost.txt"), false);
        index.note_created(&tree.path("src/main.rs/lost.txt"), false);
        index.note_created(&std::env::temp_dir().join("lost.txt"), false);
        assert!(index.search("lost", 10).is_empty());
        assert_eq!(wait_ready(&index), ITEM_COUNT + 4);
    }

    #[test]
    fn removing_a_folder_removes_what_is_in_it() {
        let tree = Tree::new("removed", ITEMS);
        let index = built(&tree);
        assert_eq!(names(&index, "main").len(), 2);

        index.note_removed(&tree.path("src"));
        assert!(names(&index, "main").is_empty());
        assert!(names(&index, "index").is_empty());
        assert!(names(&index, "nested").is_empty());
        assert!(names(&index, "src").is_empty());
        // src, deep, nested and three files are gone; the rest is untouched.
        assert_eq!(wait_ready(&index), ITEM_COUNT - 6);
        assert_eq!(names(&index, "notes"), ["notes.md"]);

        // A single file; and a path we never had changes nothing.
        index.note_removed(&tree.path("docs/notes.md"));
        index.note_removed(&tree.path("docs/never-there.md"));
        assert!(names(&index, "notes").is_empty());
        assert_eq!(wait_ready(&index), ITEM_COUNT - 7);

        // Nothing can be added below a removed folder, but the folder itself
        // can come back.
        index.note_created(&tree.path("src/deep/again.rs"), false);
        assert!(names(&index, "again").is_empty());
        index.note_created(&tree.path("src"), true);
        index.note_created(&tree.path("src/again.rs"), false);
        assert_eq!(index.search("again", 10)[0].path, tree.path("src/again.rs"));
    }

    #[test]
    fn rebuilding_replaces_the_contents() {
        let tree = Tree::new("rebuild", ITEMS);
        let index = built(&tree);
        index.note_created(&tree.path("src/imagined.rs"), false);
        tree.add("docs/later.txt");
        fs::remove_file(tree.path("src/index.rs")).unwrap();

        // Both roots cover the same files: nothing may be listed twice.
        index.build(vec![tree.path("src"), tree.root.clone()], || {});
        assert_eq!(wait_ready(&index), ITEM_COUNT);
        assert_eq!(names(&index, "later"), ["later.txt"]);
        assert!(names(&index, "index.rs").is_empty());
        assert!(names(&index, "imagined").is_empty());
        assert_eq!(names(&index, "main.rs"), ["main.rs"]);

        // Roots that are not there leave an empty, working index.
        index.build(vec![tree.path("no/such/folder")], || {});
        assert_eq!(wait_ready(&index), 0);
        assert!(index.search("main", 10).is_empty());
    }

    #[test]
    fn matching_helpers() {
        assert!(contains_fold(b"Hello World", b"lo w"));
        assert!(contains_fold(b"abc", b"abc"));
        assert!(!contains_fold(b"ab", b"abc"));
        assert!(!contains_fold(b"", b"a"));

        assert!(glob_match(b"*", b""));
        assert!(glob_match(b"*.txt", b"A.TXT"));
        assert!(glob_match(b"a*b*c", b"aXXbYYbZc"));
        assert!(!glob_match(b"a*b*c", b"aXXbYY"));
        assert!(glob_match(b"??", "éa".as_bytes()));
        assert!(!glob_match(b"??", "é".as_bytes()));
        assert!(!glob_match(b"*???x", "wéx".as_bytes()));
        assert!(!glob_match(b"abc", b"abcd"));

        let roots = |list: &[&str]| -> Vec<PathBuf> { list.iter().map(PathBuf::from).collect() };
        assert_eq!(distinct_roots(&roots(&["a/b", "a", "a/bc", "c", "c", ""])), roots(&["a", "c"]));
        assert_eq!(distinct_roots(&roots(&["a/b", "a/bc"])), roots(&["a/b", "a/bc"]));
    }

    /// Not a pass/fail test: scans the real folders named in the environment
    /// variable `BLITZ_INDEX_ROOTS` (separated like `PATH`) and prints how
    /// long that and a few searches took. Does nothing when it is not set.
    #[test]
    #[ignore]
    fn bench_scan_real_folders() {
        let Some(roots) = std::env::var_os("BLITZ_INDEX_ROOTS") else { return };
        let roots: Vec<PathBuf> = std::env::split_paths(&roots).collect();
        let index = Index::new();
        let wakes = Arc::new(AtomicUsize::new(0));
        let counter = wakes.clone();
        index.build(roots.clone(), move || {
            counter.fetch_add(1, Ordering::Relaxed);
        });
        let deadline = Instant::now() + Duration::from_secs(600);
        let (entries, took) = loop {
            match index.status() {
                Status::Ready { entries, took } => break (entries, took),
                _ => assert!(Instant::now() < deadline, "the scan did not finish in time"),
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        let data = index.inner.data.read().unwrap();
        println!(
            "{roots:?}: {entries} entries in {:.2} s, {:.1} MB of records, {:.1} MB of names, {} wakes",
            took.as_secs_f64(),
            (data.entries.len() * std::mem::size_of::<Entry>()) as f64 / 1e6,
            data.names.len() as f64 / 1e6,
            wakes.load(Ordering::Relaxed)
        );
        // Every entry that was kept must lead back to a root.
        let lost = data.entries.iter().filter(|e| e.flags & (F_GONE | F_ROOT) == F_GONE).count();
        println!("{lost} entries dropped because their folder was not found");
        drop(data);
        for query in ["readme", "*.rs", "e"] {
            let started = Instant::now();
            let hits = index.search(query, 200);
            println!(
                "search {query:>8}: {:>7.2} ms, {} hits, first {:?}",
                started.elapsed().as_secs_f64() * 1e3,
                hits.len(),
                hits.first().map(|h| &h.path)
            );
            assert!(hits.iter().take(20).all(|h| h.path.symlink_metadata().is_ok()));
        }
    }

    /// Not a pass/fail test: prints how long searches over a million entries
    /// take. Run with `cargo test --release index -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn bench_search_one_million() {
        const COUNT: usize = 1_000_000;
        let index = Index::synthetic(COUNT);
        assert_eq!(index.status(), Status::Ready { entries: COUNT as u64, took: Duration::ZERO });
        {
            let data = index.inner.data.read().unwrap();
            println!(
                "{COUNT} entries: {:.1} MB of records, {:.1} MB of names",
                (data.entries.len() * std::mem::size_of::<Entry>()) as f64 / 1e6,
                data.names.len() as f64 / 1e6
            );
        }
        for query in ["report", "zzzz", "*.rs", "photo 123", "folder_5000", "e", "*"] {
            let mut best = Duration::MAX;
            let mut hits = 0;
            for _ in 0..10 {
                let started = Instant::now();
                hits = index.search(query, 200).len();
                best = best.min(started.elapsed());
            }
            println!("search {query:>12}: {:>7.2} ms, {hits} hits", best.as_secs_f64() * 1e3);
        }
    }
}
