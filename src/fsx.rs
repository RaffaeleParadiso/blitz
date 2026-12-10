//! Core file-system model: compact directory entries, the fast directory
//! lister (one code path per OS), sorting, matching and formatting helpers.
//!
//! Nothing in here touches the UI. Everything that hits the disk is meant to
//! be called from a worker thread.

use std::borrow::Cow;
use std::cmp::Ordering;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering as AO};

use rayon::prelude::*;

pub const F_DIR: u8 = 1;
pub const F_HIDDEN: u8 = 2;
pub const F_SYMLINK: u8 = 4;
pub const F_READONLY: u8 = 8;
pub const F_DRIVE: u8 = 16;
/// A folder whose total size has been worked out and stored in `size`.
pub const F_SIZED: u8 = 32;
/// A cloud file that is not downloaded yet (reading it would fetch it).
pub const F_ONLINE: u8 = 64;

/// Sentinel for "modification time unknown".
pub const NO_TIME: i64 = i64::MIN;

/// Set by the lister the first time it sees a file name that the default UI
/// font cannot draw (CJK, Hangul, emoji...). The UI then loads fallback fonts
/// lazily, so the common case pays neither the startup time nor the memory.
pub static NEED_WIDE_FONTS: AtomicBool = AtomicBool::new(false);

/// One row of a listing. Kept small (40 bytes + the name) so that folders
/// with hundreds of thousands of files stay cheap to hold, sort and filter.
#[derive(Clone, Debug)]
pub struct Entry {
    /// File name. For recursive search results this is the path relative to
    /// the search root, and `name_start` points at the final component.
    pub name: Box<str>,
    pub name_start: u32,
    pub size: u64,
    /// Unix seconds, or `NO_TIME`.
    pub modified: i64,
    pub flags: u8,
    pub selected: bool,
}

impl Entry {
    pub fn new(name: String, size: u64, modified: i64, flags: u8) -> Self {
        if !NEED_WIDE_FONTS.load(AO::Relaxed) && name.as_bytes().iter().any(|&b| b >= 0xE3) {
            NEED_WIDE_FONTS.store(true, AO::Relaxed);
        }
        Entry { name: name.into_boxed_str(), name_start: 0, size, modified, flags, selected: false }
    }

    /// The final path component (what the Name column shows).
    #[inline]
    pub fn fname(&self) -> &str {
        &self.name[self.name_start as usize..]
    }

    /// For search results: the folder part of the relative path ("" otherwise).
    pub fn parent_rel(&self) -> &str {
        self.name[..self.name_start as usize].trim_end_matches(['/', '\\'])
    }

    #[inline]
    pub fn is_dir(&self) -> bool {
        self.flags & F_DIR != 0
    }

    #[inline]
    pub fn is_hidden(&self) -> bool {
        self.flags & F_HIDDEN != 0
    }

    /// Extension without the dot ("" for folders, dotfiles and extensionless files).
    pub fn ext(&self) -> &str {
        if self.is_dir() {
            return "";
        }
        let n = self.fname();
        match n.rfind('.') {
            Some(i) if i > 0 && i + 1 < n.len() => &n[i + 1..],
            _ => "",
        }
    }
}

// ---------------------------------------------------------------------------
// Directory listing
// ---------------------------------------------------------------------------

/// Lists `path`, handing entries to `sink` in batches as they are read so the
/// UI can start drawing before a huge folder has finished loading.
///
/// Windows: one `FindFirstFileExW` stream with `FindExInfoBasic` (no 8.3
/// short-name lookups) and `FIND_FIRST_EX_LARGE_FETCH` (large kernel
/// buffers). Size, timestamps and attributes arrive with every name, so a
/// listing never costs an extra system call per file. (A handle-based bulk
/// reader was measured too and came out the same: the kernel is the limit.)
#[cfg(windows)]
pub fn list_dir(path: &Path, cancel: &AtomicBool, sink: &mut dyn FnMut(Vec<Entry>)) -> io::Result<()> {
    use std::ffi::c_void;
    use std::time::Instant;
    use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_REPARSE_POINT,
        FIND_FIRST_EX_LARGE_FETCH, FindClose, FindExInfoBasic, FindExSearchNameMatch, FindFirstFileExW,
        FindNextFileW, WIN32_FIND_DATAW,
    };

    let pattern = wide_pattern(path);
    // SAFETY: `pattern` is NUL-terminated, `data` is a properly sized
    // out-buffer, and the handle is closed on every exit path below.
    unsafe {
        let mut data: WIN32_FIND_DATAW = std::mem::zeroed();
        let handle = FindFirstFileExW(
            pattern.as_ptr(),
            FindExInfoBasic,
            &mut data as *mut _ as *mut c_void,
            FindExSearchNameMatch,
            std::ptr::null(),
            FIND_FIRST_EX_LARGE_FETCH,
        );
        if handle == INVALID_HANDLE_VALUE {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(ERROR_FILE_NOT_FOUND as i32) {
                return Ok(()); // empty root
            }
            return Err(err);
        }

        let mut batch: Vec<Entry> = Vec::with_capacity(512);
        let mut last_flush = Instant::now();
        loop {
            let len = data.cFileName.iter().position(|&c| c == 0).unwrap_or(data.cFileName.len());
            let wname = &data.cFileName[..len];
            let is_dots = matches!(wname, [0x2E] | [0x2E, 0x2E]);
            if !is_dots {
                let attrs = data.dwFileAttributes;
                let mut flags = 0u8;
                if attrs & FILE_ATTRIBUTE_DIRECTORY != 0 {
                    flags |= F_DIR;
                }
                if attrs & FILE_ATTRIBUTE_HIDDEN != 0 {
                    flags |= F_HIDDEN;
                }
                if attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                    flags |= F_SYMLINK;
                }
                if attrs & FILE_ATTRIBUTE_READONLY != 0 {
                    flags |= F_READONLY;
                }
                // Cloud placeholders (OneDrive and friends): present in the listing,
                // contents still on the server. 0x400000 = recall on data access, 0x1000 = offline.
                if attrs & (0x0040_0000 | 0x1000) != 0 && flags & F_DIR == 0 {
                    flags |= F_ONLINE;
                }
                let size = if flags & F_DIR != 0 {
                    0
                } else {
                    ((data.nFileSizeHigh as u64) << 32) | data.nFileSizeLow as u64
                };
                let ft = ((data.ftLastWriteTime.dwHighDateTime as u64) << 32)
                    | data.ftLastWriteTime.dwLowDateTime as u64;
                batch.push(Entry::new(String::from_utf16_lossy(wname), size, filetime_to_unix(ft), flags));

                if batch.len() >= 16384 || (batch.len() & 0xFF == 0 && last_flush.elapsed().as_millis() >= 30) {
                    if cancel.load(AO::Relaxed) {
                        break;
                    }
                    sink(std::mem::take(&mut batch));
                    last_flush = Instant::now();
                }
            }
            if FindNextFileW(handle, &mut data) == 0 {
                break;
            }
        }
        FindClose(handle);
        if !batch.is_empty() && !cancel.load(AO::Relaxed) {
            sink(batch);
        }
    }
    Ok(())
}

/// `path\*` as a NUL-terminated wide string, switching to the `\\?\` form
/// when the path is too long for the classic Win32 limit.
#[cfg(windows)]
fn wide_pattern(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    const BS: u16 = b'\\' as u16;
    let raw: Vec<u16> = path.as_os_str().encode_wide().map(|c| if c == b'/' as u16 { BS } else { c }).collect();
    let mut w: Vec<u16> = Vec::with_capacity(raw.len() + 12);
    let verbatim = raw.starts_with(&[BS, BS, b'?' as u16, BS]);
    if raw.len() > 240 && !verbatim {
        if raw.starts_with(&[BS, BS]) {
            w.extend(r"\\?\UNC\".encode_utf16());
            w.extend_from_slice(&raw[2..]);
        } else {
            w.extend(r"\\?\".encode_utf16());
            w.extend_from_slice(&raw);
        }
    } else {
        w.extend_from_slice(&raw);
    }
    if w.last() != Some(&BS) {
        w.push(BS);
    }
    w.push(b'*' as u16);
    w.push(0);
    w
}

#[cfg(windows)]
#[inline]
fn filetime_to_unix(ft: u64) -> i64 {
    if ft == 0 { NO_TIME } else { (ft / 10_000_000) as i64 - 11_644_473_600 }
}

/// Unix: `readdir` gives names (and usually the file type) for free, but
/// size and mtime need a `stat` per file. Those are fanned out over all cores,
/// which matters most on slow mounts such as `/mnt/c` under WSL2.
#[cfg(unix)]
pub fn list_dir(path: &Path, cancel: &AtomicBool, sink: &mut dyn FnMut(Vec<Entry>)) -> io::Result<()> {
    use std::fs::DirEntry;
    use std::os::unix::fs::MetadataExt;

    fn make(e: &DirEntry) -> Entry {
        let name = e.file_name().to_string_lossy().into_owned();
        let ft = e.file_type().ok();
        let is_link = ft.is_some_and(|t| t.is_symlink());
        let md = if is_link { std::fs::metadata(e.path()).or_else(|_| e.metadata()) } else { e.metadata() };
        let mut flags = 0u8;
        if name.starts_with('.') {
            flags |= F_HIDDEN;
        }
        if is_link {
            flags |= F_SYMLINK;
        }
        let (mut size, mut modified) = (0, NO_TIME);
        match md {
            Ok(md) => {
                if md.is_dir() {
                    flags |= F_DIR;
                } else {
                    size = md.len();
                }
                if md.permissions().readonly() {
                    flags |= F_READONLY;
                }
                modified = md.mtime();
            }
            Err(_) => {
                if ft.is_some_and(|t| t.is_dir()) {
                    flags |= F_DIR;
                }
            }
        }
        Entry::new(name, size, modified, flags)
    }

    /// Stats a batch. A few entries are timed first: on a fast local file
    /// system a stat costs well under a microsecond and a plain loop wins;
    /// on a slow mount (9p, network) or for a huge batch, fan out instead.
    fn flush(pending: &mut Vec<DirEntry>, sink: &mut dyn FnMut(Vec<Entry>)) {
        if pending.is_empty() {
            return;
        }
        let probe = pending.len().min(8);
        let t = std::time::Instant::now();
        let mut batch: Vec<Entry> = Vec::with_capacity(pending.len());
        batch.extend(pending[..probe].iter().map(make));
        let rest = &pending[probe..];
        let estimate = t.elapsed().as_secs_f64() / probe as f64 * rest.len() as f64;
        if estimate > 0.008 {
            batch.par_extend(rest.par_iter().with_min_len(16).map(make));
        } else {
            batch.extend(rest.iter().map(make));
        }
        pending.clear();
        sink(batch);
    }

    let mut pending: Vec<DirEntry> = Vec::with_capacity(1024);
    for e in std::fs::read_dir(path)? {
        let Ok(e) = e else { continue };
        pending.push(e);
        if pending.len() >= 4096 {
            if cancel.load(AO::Relaxed) {
                return Ok(());
            }
            flush(&mut pending, sink);
        }
    }
    if !cancel.load(AO::Relaxed) {
        flush(&mut pending, sink);
    }
    Ok(())
}

/// Full path of an entry that lives in (or, for search results, below) `dir`.
pub fn entry_path(dir: &Path, e: &Entry) -> PathBuf {
    dir.join(&*e.name)
}

// ---------------------------------------------------------------------------
// Sorting
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SortKey {
    Name,
    Modified,
    Type,
    Size,
}

/// Sorts in place, folders first. Large listings are sorted on all cores.
pub fn sort_entries(entries: &mut [Entry], key: SortKey, asc: bool) {
    let cmp = move |a: &Entry, b: &Entry| -> Ordering {
        b.is_dir().cmp(&a.is_dir()).then_with(|| {
            let o = match key {
                SortKey::Name => natural_cmp(a.fname(), b.fname()),
                SortKey::Modified => a.modified.cmp(&b.modified),
                SortKey::Size => a.size.cmp(&b.size),
                SortKey::Type => cmp_ci(a.ext(), b.ext()),
            };
            // Items that are equal in what the list is ordered by (folders
            // whose size is not known, files of one type) stay in name order
            // whichever way the column points.
            (if asc { o } else { o.reverse() }).then_with(|| natural_cmp(a.fname(), b.fname()))
        })
    };
    if entries.len() > 4096 {
        entries.par_sort_unstable_by(cmp);
    } else {
        entries.sort_unstable_by(cmp);
    }
}

fn cmp_ci(a: &str, b: &str) -> Ordering {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    for (x, y) in a.iter().zip(b) {
        let o = x.to_ascii_lowercase().cmp(&y.to_ascii_lowercase());
        if o != Ordering::Equal {
            return o;
        }
    }
    a.len().cmp(&b.len())
}

/// Case-insensitive "natural" order: `file2` sorts before `file10`.
/// Allocation-free, works directly on the UTF-8 bytes.
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (x, y) = (a.as_bytes(), b.as_bytes());
    let (mut i, mut j) = (0, 0);
    while i < x.len() && j < y.len() {
        let (ca, cb) = (x[i], y[j]);
        if ca.is_ascii_digit() && cb.is_ascii_digit() {
            while i < x.len() && x[i] == b'0' {
                i += 1;
            }
            while j < y.len() && y[j] == b'0' {
                j += 1;
            }
            let (si, sj) = (i, j);
            while i < x.len() && x[i].is_ascii_digit() {
                i += 1;
            }
            while j < y.len() && y[j].is_ascii_digit() {
                j += 1;
            }
            let o = (i - si).cmp(&(j - sj)).then_with(|| x[si..i].cmp(&y[sj..j]));
            if o != Ordering::Equal {
                return o;
            }
            continue;
        }
        let o = ca.to_ascii_lowercase().cmp(&cb.to_ascii_lowercase());
        if o != Ordering::Equal {
            return o;
        }
        i += 1;
        j += 1;
    }
    (x.len() - i).cmp(&(y.len() - j)).then_with(|| x.cmp(y))
}

// ---------------------------------------------------------------------------
// Name matching (quick filter and recursive search)
// ---------------------------------------------------------------------------

/// Case-insensitive substring match, or a glob when the query has `*` / `?`.
#[derive(Clone)]
pub struct Matcher {
    needle: String,
    glob: bool,
}

impl Matcher {
    pub fn new(query: &str) -> Self {
        let needle = query.trim().to_lowercase();
        let glob = needle.contains(['*', '?']);
        Matcher { needle, glob }
    }

    pub fn is_empty(&self) -> bool {
        self.needle.is_empty()
    }

    pub fn matches(&self, name: &str) -> bool {
        if self.needle.is_empty() {
            return true;
        }
        if name.is_ascii() {
            if self.glob {
                glob_match(self.needle.as_bytes(), name.as_bytes())
            } else {
                contains_ascii_ci(name.as_bytes(), self.needle.as_bytes())
            }
        } else {
            let lower = name.to_lowercase();
            if self.glob {
                glob_match(self.needle.as_bytes(), lower.as_bytes())
            } else {
                lower.contains(&self.needle)
            }
        }
    }
}

/// `needle` must already be lowercase.
pub fn contains_ascii_ci(hay: &[u8], needle: &[u8]) -> bool {
    if needle.len() > hay.len() {
        return false;
    }
    let first = needle[0];
    'outer: for start in 0..=(hay.len() - needle.len()) {
        if hay[start].to_ascii_lowercase() != first {
            continue;
        }
        for k in 1..needle.len() {
            if hay[start + k].to_ascii_lowercase() != needle[k] {
                continue 'outer;
            }
        }
        return true;
    }
    false
}

/// Classic iterative wildcard match; `pat` is lowercase, `text` is folded on the fly.
fn glob_match(pat: &[u8], text: &[u8]) -> bool {
    let (mut p, mut t) = (0, 0);
    let (mut star, mut mark) = (usize::MAX, 0);
    while t < text.len() {
        if p < pat.len() && (pat[p] == b'?' || pat[p] == text[t].to_ascii_lowercase()) {
            p += 1;
            t += 1;
        } else if p < pat.len() && pat[p] == b'*' {
            star = p;
            mark = t;
            p += 1;
        } else if star != usize::MAX {
            p = star + 1;
            mark += 1;
            t = mark;
        } else {
            return false;
        }
    }
    while p < pat.len() && pat[p] == b'*' {
        p += 1;
    }
    p == pat.len()
}


// ---------------------------------------------------------------------------
// Search queries with filters
// ---------------------------------------------------------------------------

/// One condition of a search besides the name.
#[derive(Clone, Debug, PartialEq)]
enum Filter {
    SizeAtLeast(u64),
    SizeAtMost(u64),
    Kind(Kind),
    /// Any file (not a folder).
    File,
    Ext(Vec<String>),
    ModifiedAfter(i64),
    ModifiedBefore(i64),
}

/// What is typed in the search box: words to find in the name, plus filters
/// written as `key:value`:
///
/// * `size:>10mb`, `size:<500kb`
/// * `type:image` (also video, audio, doc, archive, code, text, app, folder, file)
/// * `ext:pdf` or `ext:jpg,png`
/// * `modified:today`, `yesterday`, `week`, `month`, `year`, or `modified:>2026-01-31` / `<2026-01-31`
///
/// Anything that is not a recognised filter is part of the name.
#[derive(Clone)]
pub struct Query {
    pub name: Matcher,
    /// The name part as typed (what a search inside files looks for).
    pub text: String,
    filters: Vec<Filter>,
}

fn parse_size(text: &str) -> Option<u64> {
    let t = text.trim().to_ascii_lowercase();
    let split = t.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(t.len());
    let number: f64 = t[..split].parse().ok()?;
    let unit = match t[split..].trim() {
        "" | "b" => 1.0,
        "k" | "kb" => 1024.0,
        "m" | "mb" => 1024.0 * 1024.0,
        "g" | "gb" => 1024.0 * 1024.0 * 1024.0,
        "t" | "tb" => 1024.0f64.powi(4),
        _ => return None,
    };
    Some((number * unit) as u64)
}

/// `2026-01-31` as unix seconds at local midnight.
fn parse_date(text: &str) -> Option<i64> {
    use chrono::TimeZone;
    let date = chrono::NaiveDate::parse_from_str(text.trim(), "%Y-%m-%d").ok()?;
    let midnight = date.and_hms_opt(0, 0, 0)?;
    chrono::Local.from_local_datetime(&midnight).single().map(|t| t.timestamp())
}

impl Query {
    pub fn parse(input: &str) -> Query {
        use chrono::TimeZone;
        let now = chrono::Local::now();
        let today = now.date_naive().and_hms_opt(0, 0, 0).and_then(|m| chrono::Local.from_local_datetime(&m).single());
        let today = today.map(|t| t.timestamp()).unwrap_or_else(|| now.timestamp());
        const DAY: i64 = 86_400;

        let mut words: Vec<&str> = Vec::new();
        let mut filters = Vec::new();
        for token in input.split_whitespace() {
            let parsed = token.split_once(':').and_then(|(key, value)| {
                let value_lower = value.to_ascii_lowercase();
                match key.to_ascii_lowercase().as_str() {
                    "size" => {
                        if let Some(v) = value.strip_prefix('>') {
                            parse_size(v).map(Filter::SizeAtLeast)
                        } else if let Some(v) = value.strip_prefix('<') {
                            parse_size(v).map(Filter::SizeAtMost)
                        } else {
                            None
                        }
                    }
                    "type" | "kind" => match value_lower.as_str() {
                        "image" | "images" | "picture" | "pictures" | "photo" => Some(Filter::Kind(Kind::Image)),
                        "video" | "videos" => Some(Filter::Kind(Kind::Video)),
                        "audio" | "music" => Some(Filter::Kind(Kind::Audio)),
                        "doc" | "docs" | "document" | "documents" => Some(Filter::Kind(Kind::Doc)),
                        "archive" | "archives" | "zip" => Some(Filter::Kind(Kind::Archive)),
                        "code" => Some(Filter::Kind(Kind::Code)),
                        "text" => Some(Filter::Kind(Kind::Text)),
                        "app" | "apps" | "program" => Some(Filter::Kind(Kind::Exec)),
                        "folder" | "folders" | "dir" => Some(Filter::Kind(Kind::Folder)),
                        "file" | "files" => Some(Filter::File),
                        _ => None,
                    },
                    "ext" => {
                        let list: Vec<String> = value_lower.split(',').map(|x| x.trim_start_matches('.').to_string()).filter(|x| !x.is_empty()).collect();
                        (!list.is_empty()).then_some(Filter::Ext(list))
                    }
                    "modified" | "date" => match value_lower.as_str() {
                        "today" => Some(Filter::ModifiedAfter(today)),
                        "yesterday" => Some(Filter::ModifiedAfter(today - DAY)),
                        "week" => Some(Filter::ModifiedAfter(today - 7 * DAY)),
                        "month" => Some(Filter::ModifiedAfter(today - 31 * DAY)),
                        "year" => Some(Filter::ModifiedAfter(today - 365 * DAY)),
                        _ => {
                            if let Some(v) = value.strip_prefix('>') {
                                parse_date(v).map(Filter::ModifiedAfter)
                            } else if let Some(v) = value.strip_prefix('<') {
                                parse_date(v).map(Filter::ModifiedBefore)
                            } else {
                                None
                            }
                        }
                    },
                    _ => None,
                }
            });
            match parsed {
                Some(filter) => filters.push(filter),
                None => words.push(token),
            }
        }
        let text = words.join(" ");
        Query { name: Matcher::new(&text), text, filters }
    }

    /// Nothing typed at all (not even a filter).
    pub fn is_empty(&self) -> bool {
        self.name.is_empty() && self.filters.is_empty()
    }


    /// Checks the filters only (the name is matched separately, before the
    /// cost of looking up a file's details is paid).
    pub fn filters_match(&self, e: &Entry) -> bool {
        self.filters.iter().all(|f| match f {
            Filter::SizeAtLeast(n) => !e.is_dir() && e.size >= *n,
            Filter::SizeAtMost(n) => !e.is_dir() && e.size <= *n,
            Filter::Kind(kind) => kind_of(e) == *kind,
            Filter::File => !e.is_dir(),
            Filter::Ext(list) => !e.is_dir() && list.iter().any(|x| x.eq_ignore_ascii_case(e.ext())),
            Filter::ModifiedAfter(t) => e.modified != NO_TIME && e.modified >= *t,
            Filter::ModifiedBefore(t) => e.modified != NO_TIME && e.modified < *t,
        })
    }

    pub fn matches(&self, e: &Entry) -> bool {
        self.name.matches(e.fname()) && self.filters_match(e)
    }
}
// ---------------------------------------------------------------------------
// Formatting
// ---------------------------------------------------------------------------

pub fn fmt_size(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["B", "KB", "MB", "GB", "TB", "PB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut v = bytes as f64;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if v >= 100.0 {
        format!("{v:.0} {}", UNITS[u])
    } else if v >= 10.0 {
        format!("{v:.1} {}", UNITS[u])
    } else {
        format!("{v:.2} {}", UNITS[u])
    }
}

/// `1234567` -> `1,234,567`.
pub fn fmt_count(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

pub fn fmt_time(unix: i64) -> String {
    use chrono::TimeZone;
    if unix == NO_TIME {
        return String::new();
    }
    match chrono::Local.timestamp_opt(unix, 0).single() {
        Some(t) => t.format(crate::settings::DateStyle::current().pattern()).to_string(),
        None => String::new(),
    }
}

pub fn fmt_duration(d: std::time::Duration) -> String {
    let us = d.as_micros();
    if us < 1000 {
        format!("{us} µs")
    } else if us < 100_000 {
        format!("{:.1} ms", us as f64 / 1000.0)
    } else if us < 1_000_000 {
        format!("{} ms", us / 1000)
    } else {
        format!("{:.2} s", us as f64 / 1e6)
    }
}

/// Broad category of a file, used for icon colour.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Folder,
    Drive,
    Image,
    Video,
    Audio,
    Archive,
    Code,
    Doc,
    Exec,
    Text,
    Other,
}

pub fn kind_of(e: &Entry) -> Kind {
    if e.flags & F_DRIVE != 0 {
        return Kind::Drive;
    }
    if e.is_dir() {
        return Kind::Folder;
    }
    let ext = e.ext();
    if ext.is_empty() || ext.len() > 8 {
        return Kind::Other;
    }
    let mut buf = [0u8; 8];
    let lower = &mut buf[..ext.len()];
    lower.copy_from_slice(ext.as_bytes());
    lower.make_ascii_lowercase();
    match &*lower {
        b"png" | b"jpg" | b"jpeg" | b"gif" | b"bmp" | b"webp" | b"svg" | b"ico" | b"tif" | b"tiff" | b"heic"
        | b"avif" | b"psd" | b"raw" => Kind::Image,
        b"mp4" | b"mkv" | b"avi" | b"mov" | b"webm" | b"wmv" | b"flv" | b"m4v" | b"mpg" | b"mpeg" => Kind::Video,
        b"mp3" | b"wav" | b"flac" | b"ogg" | b"m4a" | b"aac" | b"opus" | b"wma" | b"mid" => Kind::Audio,
        b"zip" | b"7z" | b"rar" | b"tar" | b"gz" | b"xz" | b"bz2" | b"zst" | b"tgz" | b"iso" | b"cab" | b"deb"
        | b"rpm" | b"jar" => Kind::Archive,
        b"rs" | b"c" | b"h" | b"cpp" | b"hpp" | b"cc" | b"cs" | b"java" | b"kt" | b"go" | b"py" | b"js" | b"ts"
        | b"jsx" | b"tsx" | b"html" | b"htm" | b"css" | b"scss" | b"json" | b"toml" | b"yaml" | b"yml"
        | b"xml" | b"sh" | b"bash" | b"ps1" | b"bat" | b"cmd" | b"rb" | b"php" | b"swift" | b"lua" | b"sql"
        | b"vue" | b"zig" | b"lock" => Kind::Code,
        b"pdf" | b"doc" | b"docx" | b"xls" | b"xlsx" | b"ppt" | b"pptx" | b"odt" | b"ods" | b"odp" | b"rtf"
        | b"epub" | b"csv" => Kind::Doc,
        b"exe" | b"msi" | b"dll" | b"sys" | b"com" | b"appimage" | b"so" | b"bin" | b"apk" | b"lnk" => Kind::Exec,
        b"txt" | b"md" | b"log" | b"ini" | b"cfg" | b"conf" | b"nfo" => Kind::Text,
        _ => Kind::Other,
    }
}

/// Text for the Type column.
pub fn type_name(e: &Entry) -> Cow<'static, str> {
    if e.flags & F_DRIVE != 0 {
        return Cow::Borrowed("Drive");
    }
    if e.is_dir() {
        return Cow::Borrowed(if e.flags & F_SYMLINK != 0 { "Folder link" } else { "File folder" });
    }
    let ext = e.ext();
    if ext.is_empty() {
        return Cow::Borrowed("File");
    }
    let lower = ext.to_ascii_lowercase();
    let friendly = match lower.as_str() {
        "txt" => "Text document",
        "md" => "Markdown document",
        "pdf" => "PDF document",
        "png" => "PNG image",
        "jpg" | "jpeg" => "JPEG image",
        "gif" => "GIF image",
        "svg" => "SVG image",
        "webp" => "WebP image",
        "mp3" => "MP3 audio",
        "wav" => "WAV audio",
        "flac" => "FLAC audio",
        "mp4" => "MP4 video",
        "mkv" => "MKV video",
        "zip" => "ZIP archive",
        "7z" => "7-Zip archive",
        "rar" => "RAR archive",
        "gz" | "tgz" => "Gzip archive",
        "exe" => "Application",
        "msi" => "Windows installer",
        "dll" => "Application extension",
        "lnk" => "Shortcut",
        "bat" | "cmd" => "Windows batch file",
        "ps1" => "PowerShell script",
        "sh" => "Shell script",
        "rs" => "Rust source",
        "py" => "Python source",
        "js" => "JavaScript source",
        "ts" => "TypeScript source",
        "html" | "htm" => "HTML document",
        "css" => "Stylesheet",
        "json" => "JSON file",
        "toml" => "TOML file",
        "yaml" | "yml" => "YAML file",
        "xml" => "XML file",
        "docx" | "doc" => "Word document",
        "xlsx" | "xls" => "Excel workbook",
        "pptx" | "ppt" => "PowerPoint presentation",
        "csv" => "CSV file",
        "log" => "Log file",
        "ini" | "cfg" | "conf" => "Configuration file",
        "iso" => "Disc image",
        _ => return Cow::Owned(format!("{} file", lower.to_ascii_uppercase())),
    };
    Cow::Borrowed(friendly)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_filters() {
        let file = |name: &str, size: u64, modified: i64| Entry::new(name.to_string(), size, modified, 0);
        let folder = Entry::new("Photos".to_string(), 0, 0, F_DIR);
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;

        // Words and filters together: both must hold.
        let q = Query::parse("report size:>1mb");
        assert_eq!(q.text.trim(), "report");
        assert!(q.matches(&file("Report 2026.pdf", 5 << 20, now)));
        assert!(!q.matches(&file("Report 2026.pdf", 10, now)));
        assert!(!q.matches(&file("notes.pdf", 5 << 20, now)));

        // Filters alone.
        let q = Query::parse("size:<500kb");
        assert!(q.matches(&file("a.bin", 499 * 1024, now)) && !q.matches(&file("a.bin", 501 * 1024, now)));
        let q = Query::parse("ext:jpg,png");
        assert!(q.matches(&file("a.JPG", 1, now)) && q.matches(&file("b.png", 1, now)) && !q.matches(&file("c.gif", 1, now)));
        let q = Query::parse("type:image");
        assert!(q.matches(&file("a.webp", 1, now)) && !q.matches(&file("a.txt", 1, now)));
        assert!(Query::parse("type:folder").matches(&folder) && !Query::parse("type:file").matches(&folder));

        // Dates: "today" takes something from a minute ago, not from last year.
        let q = Query::parse("modified:today");
        assert!(q.matches(&file("a", 1, now - 60)) && !q.matches(&file("a", 1, now - 400 * 86_400)));
        let q = Query::parse("modified:<2001-01-01");
        assert!(q.matches(&file("a", 1, 946_684_800)) && !q.matches(&file("a", 1, now)));

        // Nothing typed matches everything; an unknown filter is just a word to look for.
        assert!(Query::parse("  ").is_empty());
        assert!(!Query::parse("colour:red").matches(&file("a.txt", 1, now)));
        assert!(Query::parse("colour:red").matches(&file("colour:red.txt", 1, now)));
    }

    #[test]
    fn natural_order() {
        assert_eq!(natural_cmp("file2", "file10"), Ordering::Less);
        assert_eq!(natural_cmp("File2", "file2"), Ordering::Less);
        assert_eq!(natural_cmp("a", "B"), Ordering::Less);
        assert_eq!(natural_cmp("img007", "img7"), Ordering::Less);
        assert_eq!(natural_cmp("abc", "abc"), Ordering::Equal);
        assert_eq!(natural_cmp("abc", "abcd"), Ordering::Less);
    }

    #[test]
    fn matching() {
        assert!(Matcher::new("REP").matches("my-report.txt"));
        assert!(!Matcher::new("xyz").matches("my-report.txt"));
        assert!(Matcher::new("*.TXT").matches("my-report.txt"));
        assert!(Matcher::new("my*rep?rt*").matches("My-Report.txt"));
        assert!(!Matcher::new("*.rs").matches("my-report.txt"));
        assert!(Matcher::new("é").matches("CAFÉ.txt"));
        assert!(Matcher::new("").matches("anything"));
    }

    #[test]
    fn formatting() {
        assert_eq!(fmt_size(0), "0 B");
        assert_eq!(fmt_size(1023), "1023 B");
        assert_eq!(fmt_size(1536), "1.50 KB");
        assert_eq!(fmt_size(10 * 1024 * 1024), "10.0 MB");
        assert_eq!(fmt_count(1234567), "1,234,567");
        assert_eq!(fmt_count(12), "12");
    }

    #[test]
    fn equal_items_stay_in_name_order() {
        let folder = |name: &str| Entry::new(name.to_string(), 0, 0, F_DIR);
        let file = |name: &str, size: u64| Entry::new(name.to_string(), size, 0, 0);
        let mut all = vec![folder("b"), file("z.txt", 7), folder("a"), file("y.txt", 7), file("x.txt", 9), folder("c")];
        let names = |all: &[Entry]| all.iter().map(|e| e.name.to_string()).collect::<Vec<_>>();
        // Largest first: folders without a size and files of one size read A to Z.
        sort_entries(&mut all, SortKey::Size, false);
        assert_eq!(names(&all), ["a", "b", "c", "x.txt", "y.txt", "z.txt"]);
        sort_entries(&mut all, SortKey::Size, true);
        assert_eq!(names(&all), ["a", "b", "c", "y.txt", "z.txt", "x.txt"]);
        // By name, the direction turns everything round.
        sort_entries(&mut all, SortKey::Name, false);
        assert_eq!(names(&all), ["c", "b", "a", "z.txt", "y.txt", "x.txt"]);
    }

    #[test]
    fn extension() {
        let e = Entry::new("a.tar.gz".into(), 0, 0, 0);
        assert_eq!(e.ext(), "gz");
        assert_eq!(Entry::new(".bashrc".into(), 0, 0, 0).ext(), "");
        assert_eq!(Entry::new("folder.d".into(), 0, 0, F_DIR).ext(), "");
    }

    #[test]
    fn lists_a_real_directory() {
        let dir = std::env::temp_dir().join(format!("blitz-test-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("a.txt"), b"hello").unwrap();
        let mut all = Vec::new();
        list_dir(&dir, &AtomicBool::new(false), &mut |b| all.extend(b)).unwrap();
        sort_entries(&mut all, SortKey::Name, true);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!((&*all[0].name, all[0].is_dir()), ("sub", true));
        assert_eq!((&*all[1].name, all[1].size), ("a.txt", 5));
        assert!(all[1].modified > 1_600_000_000);
    }
}
