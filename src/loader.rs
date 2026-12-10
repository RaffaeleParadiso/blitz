//! Background workers that feed the UI: directory loads, recursive search
//! and folder-size totals. The UI thread never blocks on the disk; it only
//! drains channels and atomics.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use eframe::egui::Context;
use ignore::{WalkBuilder, WalkState};

use crate::fsx::{self, Entry, F_DIR, F_HIDDEN, F_SYMLINK, NO_TIME};
use crate::index::Index;

pub const MAX_SEARCH_RESULTS: usize = 200_000;

pub enum Msg {
    Chunk(Vec<Entry>),
    Done { error: Option<String>, elapsed: Duration, truncated: bool },
}

/// A running load. Dropping it cancels the worker.
pub struct Load {
    pub rx: Receiver<Msg>,
    cancel: Arc<AtomicBool>,
}

impl Drop for Load {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// Lists one directory (or the drive list when `path` is empty).
pub fn list(path: PathBuf, ctx: Context) -> Load {
    let (tx, rx) = channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = cancel.clone();
    std::thread::Builder::new()
        .name("lister".into())
        .spawn(move || {
            let t0 = Instant::now();
            let result = if path.as_os_str().is_empty() {
                #[cfg(windows)]
                let _ = tx.send(Msg::Chunk(crate::platform::drive_entries()));
                Ok(())
            } else if let Some(folder) = crate::onedrive::locate(&path) {
                // A folder on OneDrive: asked for from Microsoft's service.
                crate::onedrive::list(&folder, &flag, &mut |batch| {
                    let _ = tx.send(Msg::Chunk(batch));
                    ctx.request_repaint();
                })
            } else if crate::remote::is_remote(&path) {
                // A folder on a server: asked for over SFTP.
                match crate::remote::locate(&path) {
                    Some((host, folder)) => crate::remote::list(&host, &folder, &flag, &mut |batch| {
                        let _ = tx.send(Msg::Chunk(batch));
                        ctx.request_repaint();
                    }),
                    None => Err(std::io::Error::other("That is not a usable sftp address.")),
                }
            } else if let Some((file, inner)) = crate::arcview::locate(&path) {
                // A folder inside an archive: listed from its table of contents.
                crate::arcview::entries(&file, &inner).map(|batch| {
                    let _ = tx.send(Msg::Chunk(batch));
                })
            } else {
                fsx::list_dir(&path, &flag, &mut |batch| {
                    let _ = tx.send(Msg::Chunk(batch));
                    ctx.request_repaint();
                })
            };
            let _ = tx.send(Msg::Done {
                error: result.err().map(|e| friendly_io_error(&e)),
                elapsed: t0.elapsed(),
                truncated: false,
            });
            ctx.request_repaint();
        })
        .expect("spawn lister thread");
    Load { rx, cancel }
}

fn friendly_io_error(e: &std::io::Error) -> String {
    use std::io::ErrorKind::*;
    match e.kind() {
        NotFound => "This folder does not exist.".to_string(),
        PermissionDenied => "You don't have permission to open this folder.".to_string(),
        NotADirectory => "This is not a folder.".to_string(),
        _ => e.to_string(),
    }
}

/// Per-thread result buffer for the parallel walker; flushes what is left
/// when the walker thread finishes.
struct Flusher {
    buf: Vec<Entry>,
    last: Instant,
    tx: Sender<Msg>,
    ctx: Context,
}

impl Flusher {
    fn push(&mut self, e: Entry) {
        self.buf.push(e);
        if self.buf.len() >= 512 || self.last.elapsed() > Duration::from_millis(40) {
            self.flush();
        }
    }
    fn flush(&mut self) {
        if !self.buf.is_empty() {
            let _ = self.tx.send(Msg::Chunk(std::mem::take(&mut self.buf)));
            self.ctx.request_repaint();
        }
        self.last = Instant::now();
    }
}

impl Drop for Flusher {
    fn drop(&mut self) {
        self.flush();
    }
}

fn dirent_hidden(d: &ignore::DirEntry) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        d.metadata().map(|m| m.file_attributes() & 0x2 != 0).unwrap_or(false)
    }
    #[cfg(unix)]
    {
        d.file_name().as_encoded_bytes().first() == Some(&b'.')
    }
}

fn walker(root: &Path, show_hidden: bool) -> ignore::WalkParallel {
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).min(16);
    let is_fs_root = root == Path::new("/");
    WalkBuilder::new(root)
        .standard_filters(false)
        .hidden(false)
        .follow_links(false)
        .threads(threads)
        .filter_entry(move |d| {
            if d.depth() == 0 {
                return true;
            }
            if !show_hidden && dirent_hidden(d) {
                return false;
            }
            // Never descend into the kernel's virtual trees when searching "/".
            if is_fs_root && d.depth() == 1 {
                let n = d.file_name();
                if n == "proc" || n == "sys" || n == "dev" {
                    return false;
                }
            }
            true
        })
        .build_parallel()
}

/// Recursive name search below `root`, on all cores, streaming matches.
/// Result entries carry their path relative to `root` in `Entry::name`.
pub fn search(root: PathBuf, query: String, show_hidden: bool, inside_files: bool, ctx: Context) -> Load {
    let (tx, rx) = channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = cancel.clone();
    std::thread::Builder::new()
        .name("search".into())
        .spawn(move || {
            let t0 = Instant::now();
            // "report size:>1mb type:doc": words for the name plus filters.
            let query = Arc::new(fsx::Query::parse(&query));
            // For a search inside files: the text to look for, lower-cased.
            let needle: Arc<[u8]> = query.text.trim().to_lowercase().into_bytes().into();
            let found = Arc::new(AtomicUsize::new(0));
            let truncated = Arc::new(AtomicBool::new(false));
            walker(&root, show_hidden).run(|| {
                let mut out = Flusher { buf: Vec::new(), last: Instant::now(), tx: tx.clone(), ctx: ctx.clone() };
                let (flag, query, root, needle) = (flag.clone(), query.clone(), root.clone(), needle.clone());
                let (found, truncated) = (found.clone(), truncated.clone());
                Box::new(move |res| {
                    if flag.load(Ordering::Relaxed) {
                        return WalkState::Quit;
                    }
                    let Ok(d) = res else { return WalkState::Continue };
                    if d.depth() == 0 {
                        return WalkState::Continue;
                    }
                    let name = d.file_name().to_string_lossy();
                    // Cheapest test first: the name. (A search inside files takes every name.)
                    if !inside_files && !query.name.matches(&name) {
                        return WalkState::Continue;
                    }
                    let Ok(rel) = d.path().strip_prefix(&root) else { return WalkState::Continue };
                    let rel = rel.to_string_lossy().into_owned();
                    let name_start = (rel.len() - name.len().min(rel.len())) as u32;
                    let mut flags = 0u8;
                    let ft = d.file_type();
                    if ft.is_some_and(|t| t.is_dir()) {
                        flags |= F_DIR;
                    }
                    if ft.is_some_and(|t| t.is_symlink()) {
                        flags |= F_SYMLINK;
                    }
                    if dirent_hidden(&d) {
                        flags |= F_HIDDEN;
                    }
                    let (mut size, mut modified) = (0, NO_TIME);
                    if let Ok(md) = d.metadata() {
                        if !md.is_dir() {
                            size = md.len();
                        }
                        modified = unix_mtime(&md);
                    }
                    let mut e = Entry::new(rel, size, modified, flags);
                    e.name_start = name_start;
                    // Then the filters, and only last the costly look inside the file.
                    if !query.filters_match(&e) || (inside_files && !file_contains(&d, &needle)) {
                        return WalkState::Continue;
                    }
                    if found.fetch_add(1, Ordering::Relaxed) >= MAX_SEARCH_RESULTS {
                        truncated.store(true, Ordering::Relaxed);
                        return WalkState::Quit;
                    }
                    out.push(e);
                    WalkState::Continue
                })
            });
            let _ = tx.send(Msg::Done {
                error: None,
                elapsed: t0.elapsed(),
                truncated: truncated.load(Ordering::Relaxed),
            });
            ctx.request_repaint();
        })
        .expect("spawn search thread");
    Load { rx, cancel }
}

/// The most a search of the whole computer shows; the index ranks the best matches first.
pub const MAX_INDEX_RESULTS: usize = 5_000;

/// Name search over the whole computer, answered from the index instead of
/// the disk. Result entries carry their full path in `Entry::name`.
pub fn search_index(index: Index, query: String, show_hidden: bool, ctx: Context) -> Load {
    use rayon::prelude::*;
    let (tx, rx) = channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = cancel.clone();
    std::thread::Builder::new()
        .name("search".into())
        .spawn(move || {
            // The very first scan of the disks may still be running.
            while !index.built() {
                if flag.load(Ordering::Relaxed) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(40));
            }
            let t0 = Instant::now();
            let query = fsx::Query::parse(&query);
            // Filters alone ("size:>1gb") look at every name.
            let words = if query.text.trim().is_empty() { "*" } else { query.text.trim() };
            let hits = index.search(words, MAX_INDEX_RESULTS);
            let truncated = hits.len() >= MAX_INDEX_RESULTS;
            // The index only knows names; sizes and dates are read for the few hits.
            let entries: Vec<Entry> = hits
                .par_iter()
                .filter_map(|hit| {
                    if flag.load(Ordering::Relaxed) {
                        return None;
                    }
                    let md = std::fs::symlink_metadata(&hit.path).ok()?; // gone since it was indexed
                    let full = hit.path.to_string_lossy().into_owned();
                    let name_len = hit.path.file_name().map_or(full.len(), |n| n.to_string_lossy().len());
                    let mut flags = 0u8;
                    if md.is_dir() {
                        flags |= F_DIR;
                    }
                    if md.file_type().is_symlink() {
                        flags |= F_SYMLINK;
                    }
                    if metadata_hidden(&md, &full[full.len() - name_len.min(full.len())..]) {
                        flags |= F_HIDDEN;
                    }
                    if !show_hidden && flags & F_HIDDEN != 0 {
                        return None;
                    }
                    let size = if md.is_dir() { 0 } else { md.len() };
                    let name_start = (full.len() - name_len.min(full.len())) as u32;
                    let mut e = Entry::new(full, size, unix_mtime(&md), flags);
                    e.name_start = name_start;
                    query.filters_match(&e).then_some(e)
                })
                .collect();
            if !flag.load(Ordering::Relaxed) {
                let _ = tx.send(Msg::Chunk(entries));
                let _ = tx.send(Msg::Done { error: None, elapsed: t0.elapsed(), truncated });
                ctx.request_repaint();
            }
        })
        .expect("spawn search thread");
    Load { rx, cancel }
}

#[cfg(windows)]
fn metadata_hidden(md: &std::fs::Metadata, _name: &str) -> bool {
    use std::os::windows::fs::MetadataExt;
    md.file_attributes() & 0x2 != 0
}

#[cfg(unix)]
fn metadata_hidden(_md: &std::fs::Metadata, name: &str) -> bool {
    name.starts_with('.')
}

pub fn unix_mtime(md: &std::fs::Metadata) -> i64 {
    match md.modified() {
        Ok(t) => match t.duration_since(std::time::UNIX_EPOCH) {
            Ok(d) => d.as_secs() as i64,
            Err(e) => -(e.duration().as_secs() as i64),
        },
        Err(_) => NO_TIME,
    }
}

/// Live totals for the Properties dialog, filled in by a background walk.
#[derive(Default)]
pub struct SizeJob {
    pub bytes: AtomicU64,
    pub files: AtomicU64,
    pub dirs: AtomicU64,
    pub done: AtomicBool,
    pub cancel: AtomicBool,
}

/// Totals the size of `paths` (recursing into folders) on all cores.
pub fn measure(paths: Vec<PathBuf>, ctx: Context) -> Arc<SizeJob> {
    let job = Arc::new(SizeJob::default());
    let j = job.clone();
    std::thread::Builder::new()
        .name("measure".into())
        .spawn(move || {
            for p in paths {
                if j.cancel.load(Ordering::Relaxed) {
                    break;
                }
                let Ok(md) = std::fs::symlink_metadata(&p) else { continue };
                if !md.is_dir() {
                    j.bytes.fetch_add(md.len(), Ordering::Relaxed);
                    j.files.fetch_add(1, Ordering::Relaxed);
                    continue;
                }
                j.dirs.fetch_add(1, Ordering::Relaxed);
                walker(&p, true).run(|| {
                    let j = j.clone();
                    let ctx = ctx.clone();
                    let mut n = 0u32;
                    Box::new(move |res| {
                        if j.cancel.load(Ordering::Relaxed) {
                            return WalkState::Quit;
                        }
                        let Ok(d) = res else { return WalkState::Continue };
                        if d.depth() == 0 {
                            return WalkState::Continue;
                        }
                        if d.file_type().is_some_and(|t| t.is_dir()) {
                            j.dirs.fetch_add(1, Ordering::Relaxed);
                        } else {
                            j.files.fetch_add(1, Ordering::Relaxed);
                            if let Ok(md) = d.metadata() {
                                j.bytes.fetch_add(md.len(), Ordering::Relaxed);
                            }
                        }
                        n += 1;
                        if n % 4096 == 0 {
                            ctx.request_repaint();
                        }
                        WalkState::Continue
                    })
                });
            }
            j.done.store(true, Ordering::Relaxed);
            ctx.request_repaint();
        })
        .expect("spawn measure thread");
    job
}

/// Files larger than this are not searched for text.
const MAX_TEXT_SEARCH: u64 = 16 * 1024 * 1024;

/// True if the file is text and contains `needle` (already lower-case), ignoring case.
fn file_contains(entry: &ignore::DirEntry, needle: &[u8]) -> bool {
    if needle.is_empty() || !entry.file_type().is_some_and(|t| t.is_file()) {
        return false;
    }
    match entry.metadata() {
        Ok(md) if md.len() > 0 && md.len() <= MAX_TEXT_SEARCH => {}
        _ => return false,
    }
    let Ok(bytes) = std::fs::read(entry.path()) else { return false };
    // A zero byte near the start means a binary file: skip it.
    if bytes[..bytes.len().min(4096)].contains(&0) {
        return false;
    }
    fsx::contains_ascii_ci(&bytes, needle)
}
