//! Looking inside, unpacking and packing archives.
//!
//! * zip, tar, tar.gz / tgz and 7z are read by code built into the app.
//! * rar has no free decoder that could be built in, so it is handed to a
//!   tool the user already has: WinRAR or 7-Zip on Windows; unrar, 7z, bsdtar
//!   or unar on Linux. Without one, opening a .rar fails with a message that
//!   says what to install.
//! * Packing makes zip files only.
//!
//! An archive is untrusted input, and the rule everything here is built
//! around is that it must never get a file written outside the folder it is
//! unpacked into. Every entry name goes through [`clean`] before it is used;
//! entries that try to escape (`../` tricks, absolute paths) are refused, in
//! listings as well as when unpacking.

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Format {
    Zip,
    Tar,
    TarGz,
    SevenZ,
    Rar,
}

/// The archive format suggested by a file name, if it is one we can open.
pub fn format_of(name: &str) -> Option<Format> {
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".zip") {
        Some(Format::Zip)
    } else if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") {
        Some(Format::TarGz)
    } else if lower.ends_with(".tar") {
        Some(Format::Tar)
    } else if lower.ends_with(".7z") {
        Some(Format::SevenZ)
    } else if lower.ends_with(".rar") {
        Some(Format::Rar)
    } else {
        None
    }
}

/// The name without its archive extension ("photos.tar.gz" -> "photos").
pub fn base_name(name: &str) -> &str {
    let lower = name.to_ascii_lowercase();
    for ext in [".tar.gz", ".tgz", ".tar", ".zip", ".7z", ".rar"] {
        if lower.ends_with(ext) && name.len() > ext.len() {
            return &name[..name.len() - ext.len()];
        }
    }
    name
}

/// One file or folder inside an archive.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    /// Path inside the archive, '/'-separated, no leading or trailing slash.
    pub path: String,
    pub is_dir: bool,
    /// Uncompressed size (0 for folders).
    pub size: u64,
    /// Unix seconds, or i64::MIN when the archive does not say.
    pub modified: i64,
}

/// What `Item::modified` holds when the archive gives no date.
const NO_DATE: i64 = i64::MIN;

/// Archives come from anywhere, and a damaged one can trip up a decoder
/// library badly enough that it panics. That must cost one error message,
/// not the whole application, so every way in goes through here.
fn guarded<T>(work: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)).unwrap_or_else(|_| Err(other("This archive is damaged and could not be read.")))
}

fn other(e: impl std::fmt::Display) -> io::Error {
    io::Error::other(e.to_string())
}

// ---------------------------------------------------------------------------
// Passwords
// ---------------------------------------------------------------------------

/// How an error reads when an archive wants a password that was not given.
const NEEDS_PASSWORD: &str = "this archive is protected by a password";
/// How an error reads when the password given does not open the archive.
const WRONG_PASSWORD: &str = "the password is not the right one for this archive";

/// The passwords typed for archives, by the archive's path. They are kept in
/// memory only, until the program closes.
fn passwords() -> &'static Mutex<HashMap<PathBuf, String>> {
    static PASSWORDS: OnceLock<Mutex<HashMap<PathBuf, String>>> = OnceLock::new();
    PASSWORDS.get_or_init(Default::default)
}

/// Remembers the password to use for `archive` from now on (zip and 7z).
pub fn set_password(archive: &Path, password: &str) {
    passwords().lock().unwrap_or_else(|e| e.into_inner()).insert(archive.to_path_buf(), password.to_string());
}

fn password_for(archive: &Path) -> Option<String> {
    passwords().lock().unwrap_or_else(|e| e.into_inner()).get(archive).cloned()
}

/// Whether an error message (from listing, unpacking or opening) says that
/// the archive is waiting for a password: `Some(false)` if none was given,
/// `Some(true)` if the one given is wrong.
pub fn wants_password(message: &str) -> Option<bool> {
    if message.contains(WRONG_PASSWORD) {
        Some(true)
    } else if message.contains(NEEDS_PASSWORD) {
        Some(false)
    } else {
        None
    }
}

/// The error for an archive that could not be decrypted.
fn locked(archive: &Path) -> io::Error {
    other(if password_for(archive).is_some() { WRONG_PASSWORD } else { NEEDS_PASSWORD })
}

fn format_at(archive: &Path) -> io::Result<Format> {
    let name = archive.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    format_of(&name).ok_or_else(|| other("not an archive this app can open"))
}

fn open(archive: &Path) -> io::Result<BufReader<File>> {
    Ok(BufReader::new(File::open(archive)?))
}

fn stopped(cancel: &AtomicBool) -> bool {
    cancel.load(Ordering::Relaxed)
}

// ---------------------------------------------------------------------------
// Entry names
// ---------------------------------------------------------------------------

/// Whether an entry name, taken literally, would land outside the folder the
/// archive is unpacked into: an absolute path, or one that climbs with `..`.
/// A backslash counts as a separator everywhere. On Windows it is one, and
/// treating it the same on Linux costs nothing but an odd file name.
fn escapes(raw: &str) -> bool {
    raw.starts_with(['/', '\\'])
        || raw.split(['/', '\\']).any(|part| part == "..")
        // "C:\x" and "C:x" leave the folder on Windows, and "name:stream" is
        // not a plain file there either.
        || (cfg!(windows) && raw.contains(':'))
}

/// The one way an entry name is turned into a path: '/'-separated, without
/// empty or "." parts, no slash at either end. None for a name that escapes
/// (see [`escapes`]) or names nothing at all. Joining the result to a folder
/// can therefore only give a path inside that folder.
fn clean(raw: &str) -> Option<String> {
    if escapes(raw) || raw.contains('\0') {
        return None;
    }
    let parts: Vec<&str> = raw.split(['/', '\\']).filter(|part| !part.is_empty() && *part != ".").collect();
    if parts.is_empty() { None } else { Some(parts.join("/")) }
}

/// Whether `path` is `folder` itself or something below it.
fn covers(folder: &str, path: &str) -> bool {
    path.strip_prefix(folder).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

fn not_in_archive(path: &str) -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, format!("\"{path}\" is not in the archive"))
}

// ---------------------------------------------------------------------------
// Dates
// ---------------------------------------------------------------------------

/// Unix seconds for a date and time on this computer's clock. Zip, and the
/// listings printed by rar tools, give dates that way, without a time zone.
fn local_to_unix(year: i32, month: u32, day: u32, hour: u32, minute: u32, second: u32) -> i64 {
    use chrono::TimeZone;
    chrono::NaiveDate::from_ymd_opt(year, month, day)
        .and_then(|date| date.and_hms_opt(hour, minute, second))
        .and_then(|time| chrono::Local.from_local_datetime(&time).earliest())
        .map_or(NO_DATE, |time| time.timestamp())
}

/// Reads "2024-05-17" and "09:30", "09:30:15" or "09:30:15.1234567".
fn parse_local(date: &str, time: &str) -> i64 {
    // The digits each part starts with; whatever follows (a fraction of a second) is dropped.
    let number = |part: &str| part.split(|c: char| !c.is_ascii_digit()).next().and_then(|digits| digits.parse::<u32>().ok());
    let numbers: Vec<u32> = date.split('-').chain(time.split(':')).map_while(number).collect();
    match numbers[..] {
        [year, month, day, hour, minute, ref rest @ ..] => local_to_unix(year as i32, month, day, hour, minute, rest.first().copied().unwrap_or(0)),
        _ => NO_DATE,
    }
}

fn zip_time<R: Read>(entry: &zip::read::ZipFile<'_, R>) -> i64 {
    // Zips made on Unix carry an exact time stamp; prefer it to the classic
    // field, which is local time with no zone and a two-second step.
    for field in entry.extra_data_fields() {
        if let zip::ExtraField::ExtendedTimestamp(stamp) = field
            && let Some(seconds) = stamp.mod_time()
        {
            return i64::from(seconds);
        }
    }
    entry.last_modified().map_or(NO_DATE, |t| {
        local_to_unix(t.year().into(), t.month().into(), t.day().into(), t.hour().into(), t.minute().into(), t.second().into())
    })
}

fn sevenz_time(entry: &sevenz_rust2::ArchiveEntry) -> i64 {
    if !entry.has_last_modified_date {
        return NO_DATE;
    }
    // A Windows file time: steps of 100 ns counted from the year 1601.
    let seconds = u64::from(entry.last_modified_date) / 10_000_000;
    i64::try_from(seconds).map_or(NO_DATE, |s| s - 11_644_473_600)
}

// ---------------------------------------------------------------------------
// Listing
// ---------------------------------------------------------------------------

/// Every file and folder in the archive. Folders that are only implied by a
/// file's path ("a/b/c.txt" with no entry for "a" or "a/b") are added, so
/// every item's parent is in the list. No duplicates. Entries that would
/// escape the archive root ("../x", absolute paths) are left out.
pub fn list(archive: &Path) -> io::Result<Vec<Item>> {
    guarded(|| list_unguarded(archive))
}

fn list_unguarded(archive: &Path) -> io::Result<Vec<Item>> {
    let entries = match format_at(archive)? {
        Format::Zip => list_zip(archive)?,
        Format::Tar => list_tar(open(archive)?)?,
        // Gzip has no index: finding the names means reading the whole stream.
        Format::TarGz => list_tar(flate2::read::GzDecoder::new(open(archive)?))?,
        Format::SevenZ => list_7z(archive)?,
        Format::Rar => {
            fs::metadata(archive)?;
            rar_entries(need_rar_tool()?, archive)?
        }
    };
    Ok(tidy(entries))
}

/// Turns entries as the archive names them into the list `list` promises:
/// clean paths, escaping entries dropped, each path once, parents present
/// (and listed before their children).
fn tidy(entries: Vec<Item>) -> Vec<Item> {
    let mut items: Vec<Item> = Vec::with_capacity(entries.len());
    let mut place: HashMap<String, usize> = HashMap::new();
    for mut item in entries {
        let Some(path) = clean(&item.path) else { continue };
        for (slash, _) in path.match_indices('/') {
            let parent = &path[..slash];
            match place.get(parent) {
                // Something listed as a file has things below it after all.
                Some(&at) => {
                    items[at].is_dir = true;
                    items[at].size = 0;
                }
                None => {
                    place.insert(parent.to_string(), items.len());
                    items.push(Item { path: parent.to_string(), is_dir: true, size: 0, modified: NO_DATE });
                }
            }
        }
        if item.is_dir {
            item.size = 0;
        }
        match place.get(&path) {
            Some(&at) => {
                let known = &mut items[at];
                if !known.is_dir {
                    // The same file twice: the later entry wins, as it does when unpacking.
                    item.path = path;
                    *known = item;
                } else if item.is_dir {
                    // A folder first seen through its contents now gets its date.
                    known.modified = item.modified;
                }
            }
            None => {
                place.insert(path.clone(), items.len());
                item.path = path;
                items.push(item);
            }
        }
    }
    items
}

fn list_zip(archive: &Path) -> io::Result<Vec<Item>> {
    // A small buffer on purpose. The zip crate jumps to every entry's own
    // header (30 bytes) to describe it, and each jump refills the buffer;
    // with the usual 8 KB that is a lot of pointless reading for an archive
    // of many thousand files.
    let file = BufReader::with_capacity(512, File::open(archive)?);
    let mut zip = zip::ZipArchive::new(file).map_err(other)?;
    let mut items = Vec::new();
    for i in 0..zip.len() {
        // "Raw" skips setting up decompression, so this also lists entries
        // the app could not unpack (encrypted, or an unusual method).
        let entry = zip.by_index_raw(i).map_err(other)?;
        items.push(Item { path: entry.name().to_string(), is_dir: entry.is_dir(), size: entry.size(), modified: zip_time(&entry) });
    }
    Ok(items)
}

/// The name of a tar entry and whether it is a folder; None for the kinds
/// that are neither file nor folder. Links, devices and pipes are not shown
/// and not unpacked one by one: a link inside the unpacked tree could point
/// anywhere, and later entries would then be written through it.
fn tar_entry<R: Read>(entry: &tar::Entry<'_, R>) -> Option<(String, bool)> {
    use tar::EntryType::{Continuous, Directory, GNUSparse, Regular};
    let is_dir = match entry.header().entry_type() {
        Directory => true,
        Regular | Continuous | GNUSparse => false,
        _ => return None,
    };
    Some((String::from_utf8_lossy(&entry.path_bytes()).into_owned(), is_dir))
}

fn list_tar<R: Read>(reader: R) -> io::Result<Vec<Item>> {
    let mut archive = tar::Archive::new(reader);
    let mut items = Vec::new();
    for entry in archive.entries()? {
        let entry = entry?;
        let Some((path, is_dir)) = tar_entry(&entry) else { continue };
        let modified = entry.header().mtime().ok().and_then(|t| i64::try_from(t).ok()).unwrap_or(NO_DATE);
        items.push(Item { path, is_dir, size: entry.size(), modified });
    }
    Ok(items)
}

/// The password to hand to the 7z reader for `archive`.
fn sevenz_password(archive: &Path) -> sevenz_rust2::Password {
    password_for(archive).map_or_else(sevenz_rust2::Password::empty, |password| sevenz_rust2::Password::new(&password))
}

/// Explains a 7z error; one about the password depends on whether `archive` was given one.
fn sevenz_error_at(archive: &Path) -> impl Fn(sevenz_rust2::Error) -> io::Error + '_ {
    move |e| match e {
        sevenz_rust2::Error::PasswordRequired | sevenz_rust2::Error::MaybeBadPassword(_) => locked(archive),
        e => sevenz_error(e),
    }
}

fn sevenz_error(e: sevenz_rust2::Error) -> io::Error {
    use sevenz_rust2::Error as E;
    match e {
        E::Io(e, _) | E::FileOpen(e, _) => e,
        E::PasswordRequired | E::MaybeBadPassword(_) => other(NEEDS_PASSWORD),
        E::UnsupportedCompressionMethod(method) => other(format!("this archive is packed with a method that is not supported ({method})")),
        E::BadSignature(_) => other("not a 7z archive"),
        e => other(format!("damaged or unsupported 7z archive ({e})")),
    }
}

fn list_7z(archive: &Path) -> io::Result<Vec<Item>> {
    // Only the index at the end of the file is read; nothing is decompressed.
    // (An archive may hide even its list of names behind the password.)
    let parsed = sevenz_rust2::Archive::read(&mut open(archive)?, &sevenz_password(archive)).map_err(sevenz_error_at(archive))?;
    // Entries flagged as "anti-items" (deletion marks, meant for updating an
    // older archive) are shown like any other empty file or folder, here and
    // when unpacking. Leaving them out would be more exact, but archives
    // written by some programs, this very 7z crate among them, carry the flag
    // on every folder and empty file by mistake, and those must not vanish.
    let entries = parsed.files.iter();
    Ok(entries.map(|entry| Item { path: entry.name.clone(), is_dir: entry.is_directory, size: entry.size, modified: sevenz_time(entry) }).collect())
}

// ---------------------------------------------------------------------------
// Unpacking (zip, tar, 7z)
// ---------------------------------------------------------------------------

/// Decides where an entry goes. It is given the entry's clean path and
/// whether it is a folder, and answers with the places to write it to: none
/// to skip it, one normally, several when overlapping items were selected.
type Route<'a> = dyn FnMut(&str, bool) -> io::Result<Vec<PathBuf>> + 'a;

/// Unpacks `archive` into the (new) folder `dest`.
pub fn extract(archive: &Path, dest: &Path, cancel: &AtomicBool, done_bytes: &AtomicU64) -> io::Result<()> {
    guarded(|| extract_unguarded(archive, dest, cancel, done_bytes))
}

fn extract_unguarded(archive: &Path, dest: &Path, cancel: &AtomicBool, done_bytes: &AtomicU64) -> io::Result<()> {
    let format = format_at(archive)?;
    if format == Format::Rar {
        return rar_extract(archive, dest, cancel, done_bytes);
    }
    fs::create_dir(dest)?;
    let result = match format {
        Format::Tar => extract_tar(open(archive), dest, cancel, done_bytes),
        Format::TarGz => extract_tar(open(archive).map(flate2::read::GzDecoder::new), dest, cancel, done_bytes),
        // `inner` went through `clean`, so the joined path cannot leave `dest`.
        _ => unpack(format, archive, &mut |inner: &str, _: bool| Ok(vec![dest.join(inner)]), cancel, done_bytes),
    };
    match &result {
        // Stopped at a password: what came out before that point goes away
        // again, so that trying once more with the password starts clean. The
        // folder was made by this very call, so all that is in it is its own.
        Err(e) if wants_password(&e.to_string()).is_some() => {
            let _ = fs::remove_dir_all(dest);
        }
        // Do not leave an empty folder behind when the archive could not even
        // be opened. This only ever removes an empty folder.
        Err(_) => {
            let _ = fs::remove_dir(dest);
        }
        Ok(()) => {}
    }
    result
}

/// Unpacks only the given items (paths as returned by `list`; a folder means
/// everything below it) into the EXISTING folder `dest`. Each selected item
/// lands directly in `dest` under its own name ("docs/img/a.png" selected ->
/// "dest/a.png"; folder "docs/img" selected -> "dest/img/..."). Never
/// overwrites: an item whose name already exists in `dest` gets a unique name
/// like "a (2).png" (same rule for folders). Returns the paths created
/// directly in `dest`, in the order of `inner`.
///
/// Asking for something the archive does not hold is an error. After an error
/// nothing of this call is left in `dest`. After a cancel the result names
/// what had been started by then, for the caller to keep or remove.
pub fn extract_items(archive: &Path, inner: &[String], dest: &Path, cancel: &AtomicBool, done_bytes: &AtomicU64) -> io::Result<Vec<PathBuf>> {
    guarded(|| extract_items_unguarded(archive, inner, dest, cancel, done_bytes))
}

fn extract_items_unguarded(archive: &Path, inner: &[String], dest: &Path, cancel: &AtomicBool, done_bytes: &AtomicU64) -> io::Result<Vec<PathBuf>> {
    let format = format_at(archive)?;
    let mut picks = Vec::with_capacity(inner.len());
    for path in inner {
        let pick = clean(path).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, format!("\"{path}\" is not a path inside an archive")))?;
        picks.push(pick);
    }
    if !dest.is_dir() {
        return Err(io::Error::new(io::ErrorKind::NotFound, "the folder to unpack into does not exist"));
    }
    if picks.is_empty() {
        return Ok(Vec::new());
    }

    // Where each selected item lands in `dest`; None until it is first met.
    let mut roots: Vec<Option<PathBuf>> = vec![None; picks.len()];
    let result = if format == Format::Rar {
        rar_extract_items(archive, &picks, dest, &mut roots, cancel, done_bytes)
    } else {
        // Selected path -> its places in `inner` (a path may be given twice).
        let mut wanted: HashMap<&str, Vec<usize>> = HashMap::new();
        for (i, pick) in picks.iter().enumerate() {
            wanted.entry(pick).or_default().push(i);
        }
        let mut route = |entry: &str, is_dir: bool| -> io::Result<Vec<PathBuf>> {
            let mut targets = Vec::new();
            // The entry itself and every folder above it may be selected:
            // "a/b/c" is looked up as "a", "a/b" and "a/b/c".
            for end in entry.match_indices('/').map(|(slash, _)| slash).chain([entry.len()]) {
                let Some(places) = wanted.get(&entry[..end]) else { continue };
                let below = entry[end..].trim_start_matches('/');
                for &i in places {
                    if roots[i].is_none() {
                        // The name in `dest` is claimed when the first entry
                        // of a selection turns up, because only then is it
                        // known for sure to be a file or a folder.
                        let name = picks[i].rsplit('/').next().unwrap_or(&picks[i]);
                        roots[i] = Some(reserve(dest, name, is_dir || !below.is_empty())?);
                    }
                    if let Some(root) = &roots[i] {
                        targets.push(if below.is_empty() { root.clone() } else { root.join(below) });
                    }
                }
            }
            Ok(targets)
        };
        unpack(format, archive, &mut route, cancel, done_bytes)
    };

    let failure = match result {
        Err(e) => Some(e),
        // Everything was read without trouble, yet a selected item never turned up.
        Ok(()) if !stopped(cancel) => roots.iter().position(Option::is_none).map(|i| not_in_archive(&picks[i])),
        Ok(()) => None,
    };
    let Some(failure) = failure else {
        return Ok(roots.into_iter().flatten().filter(|root| fs::symlink_metadata(root).is_ok()).collect());
    };
    // The caller gets no list of what was made, so nothing may stay. Every
    // root was created by `reserve` in this very call, which is what makes
    // deleting it safe.
    for root in roots.iter().flatten() {
        if fs::symlink_metadata(root).is_ok_and(|meta| meta.is_dir()) {
            let _ = fs::remove_dir_all(root);
        } else {
            let _ = fs::remove_file(root);
        }
    }
    Err(failure)
}

/// Claims a name in `dest` that nothing has yet, by creating an empty file or
/// folder there: `name` itself, or else "name (2).ext", "name (3).ext", the
/// naming used for clashes everywhere in the app. Creating is what makes this
/// safe: the system refuses a name that exists, so nothing is ever overwritten
/// even if something else appears in the folder at the same moment.
fn reserve(dest: &Path, name: &str, is_dir: bool) -> io::Result<PathBuf> {
    let (stem, ext) = match name.rfind('.') {
        Some(dot) if dot > 0 => name.split_at(dot),
        _ => (name, ""),
    };
    for n in 1..100_000 {
        let path = if n == 1 { dest.join(name) } else { dest.join(format!("{stem} ({n}){ext}")) };
        let made = if is_dir { fs::create_dir(&path) } else { fs::OpenOptions::new().write(true).create_new(true).open(&path).map(drop) };
        match made {
            Ok(()) => return Ok(path),
            // Taken. Asking again instead of trusting the kind of error: a
            // folder in the way of a file is not always reported as "exists".
            Err(_) if fs::symlink_metadata(&path).is_ok() => continue,
            Err(e) => return Err(e),
        }
    }
    Err(other(format!("too many items named \"{name}\"")))
}

fn make_parent(path: &Path) -> io::Result<()> {
    path.parent().map_or(Ok(()), fs::create_dir_all)
}

fn make_folders(targets: &[PathBuf]) -> io::Result<()> {
    targets.iter().try_for_each(fs::create_dir_all)
}

/// Writes one unpacked file. The data goes to the first target; any further
/// ones are copies of it. `modified` becomes the file's date. Returns false
/// when cancelled part-way. A file that could not be finished is removed
/// rather than left looking complete.
fn pour(data: &mut dyn Read, targets: &[PathBuf], modified: i64, cancel: &AtomicBool, done_bytes: &AtomicU64) -> io::Result<bool> {
    let Some((first, more)) = targets.split_first() else { return Ok(true) };
    make_parent(first)?;
    let mut out = File::create(first)?;
    let mut write = || -> io::Result<bool> {
        let mut buffer = vec![0u8; 64 * 1024];
        loop {
            if stopped(cancel) {
                return Ok(false);
            }
            let n = match data.read(&mut buffer) {
                Ok(0) => return Ok(true),
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            };
            out.write_all(&buffer[..n])?;
            done_bytes.fetch_add(n as u64, Ordering::Relaxed);
        }
    };
    let finished = write();
    if !matches!(finished, Ok(true)) {
        drop(out);
        let _ = fs::remove_file(first);
        return finished;
    }
    if let Ok(seconds) = u64::try_from(modified) {
        // Best effort: a file with today's date is still the right file.
        let _ = out.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(seconds));
    }
    drop(out);
    for copy in more {
        make_parent(copy)?;
        fs::copy(first, copy)?;
    }
    Ok(true)
}

/// Walks through the archive and writes every entry to where `route` says.
/// Returns early, with Ok, when cancelled.
fn unpack(format: Format, archive: &Path, route: &mut Route, cancel: &AtomicBool, done_bytes: &AtomicU64) -> io::Result<()> {
    match format {
        Format::Zip => unpack_zip(archive, route, cancel, done_bytes),
        Format::Tar => unpack_tar(open(archive)?, route, cancel, done_bytes),
        Format::TarGz => unpack_tar(flate2::read::GzDecoder::new(open(archive)?), route, cancel, done_bytes),
        Format::SevenZ => unpack_7z(archive, route, cancel, done_bytes),
        Format::Rar => Err(other("rar archives are unpacked by a separate tool")),
    }
}

fn unpack_zip(archive: &Path, route: &mut Route, cancel: &AtomicBool, done_bytes: &AtomicU64) -> io::Result<()> {
    let mut zip = zip::ZipArchive::new(open(archive)?).map_err(other)?;
    let password = password_for(archive);
    for i in 0..zip.len() {
        if stopped(cancel) {
            return Ok(());
        }
        // Going by the name first keeps unwanted entries cheap: the names
        // are already in memory, opening an entry means reading the file.
        let Some(name) = zip.name_for_index(i) else { continue };
        let is_dir = name.ends_with(['/', '\\']);
        let Some(inner) = clean(name) else { continue };
        let targets = route(&inner, is_dir)?;
        if targets.is_empty() {
            continue;
        }
        if is_dir {
            make_folders(&targets)?;
            continue;
        }
        // A zip protects its files one by one, and only their contents.
        let encrypted = zip.by_index_raw(i).map_err(other)?.encrypted();
        let mut entry = match (&password, encrypted) {
            (_, false) => zip.by_index(i).map_err(other)?,
            (None, true) => return Err(locked(archive)),
            (Some(password), true) => zip.by_index_decrypt(i, password.as_bytes()).map_err(|e| match e {
                zip::result::ZipError::InvalidPassword => locked(archive),
                e => other(e),
            })?,
        };
        let modified = zip_time(&entry);
        match pour(&mut entry, &targets, modified, cancel, done_bytes) {
            Ok(true) => {}
            Ok(false) => return Ok(()),
            // The older kind of zip protection notices a wrong password only
            // when the unpacked file does not add up.
            Err(e) if encrypted && e.to_string().to_lowercase().contains("checksum") => return Err(locked(archive)),
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Unpacking selected entries of a tar. Whole archives go through
/// `extract_tar` instead, which also restores links.
fn unpack_tar<R: Read>(reader: R, route: &mut Route, cancel: &AtomicBool, done_bytes: &AtomicU64) -> io::Result<()> {
    let mut archive = tar::Archive::new(reader);
    for entry in archive.entries()? {
        if stopped(cancel) {
            return Ok(());
        }
        let mut entry = entry?;
        let Some((name, is_dir)) = tar_entry(&entry) else { continue };
        let Some(inner) = clean(&name) else { continue };
        let targets = route(&inner, is_dir)?;
        let Some((first, more)) = targets.split_first() else { continue };
        if is_dir {
            make_folders(&targets)?;
            continue;
        }
        make_parent(first)?;
        // The tar crate writes the file, so that it also gets its date and
        // its "executable" mark. `tar_entry` let only plain files through,
        // so this cannot create a link.
        entry.unpack(first)?;
        done_bytes.fetch_add(entry.size(), Ordering::Relaxed);
        for copy in more {
            make_parent(copy)?;
            fs::copy(first, copy)?;
        }
    }
    Ok(())
}

/// Unpacking a whole tar into the new folder `dest`. The tar crate does the
/// writing, one entry at a time: it restores links and permissions, and it
/// refuses by itself any entry that would end up outside `dest`, including
/// one written through a link that an earlier entry planted.
fn extract_tar<R: Read>(reader: io::Result<R>, dest: &Path, cancel: &AtomicBool, done_bytes: &AtomicU64) -> io::Result<()> {
    let mut archive = tar::Archive::new(reader?);
    // Folders are applied last, deepest first, the way `Archive::unpack`
    // does it: a read-only folder must not get its permissions before its
    // contents are in place.
    let mut folders = Vec::new();
    for entry in archive.entries()? {
        if stopped(cancel) {
            return Ok(());
        }
        let mut entry = entry?;
        // Our own check comes first, so the rule is the same for all formats.
        if clean(&String::from_utf8_lossy(&entry.path_bytes())).is_none() {
            continue;
        }
        if entry.header().entry_type() == tar::EntryType::Directory {
            folders.push(entry);
        } else {
            let size = entry.size();
            if entry.unpack_in(dest)? {
                done_bytes.fetch_add(size, Ordering::Relaxed);
            }
        }
    }
    folders.sort_by(|a, b| b.path_bytes().cmp(&a.path_bytes()));
    for mut folder in folders {
        folder.unpack_in(dest)?;
    }
    Ok(())
}

fn unpack_7z(archive: &Path, route: &mut Route, cancel: &AtomicBool, done_bytes: &AtomicU64) -> io::Result<()> {
    let mut source = open(archive)?;
    let password = sevenz_password(archive);
    let parsed = sevenz_rust2::Archive::read(&mut source, &password).map_err(sevenz_error_at(archive))?;

    // A 7z keeps its files in compressed blocks; a block can only be decoded
    // from its start. So every entry's destination is decided first, from the
    // index alone. Blocks without a wanted file are then never touched, and a
    // block is left as soon as its last wanted file is out.
    let mut plan: HashMap<&str, Vec<PathBuf>> = HashMap::new();
    let mut wanted_in_block = vec![0usize; parsed.blocks.len()];
    for (i, entry) in parsed.files.iter().enumerate() {
        if stopped(cancel) {
            return Ok(());
        }
        let Some(inner) = clean(&entry.name) else { continue };
        let targets = route(&inner, entry.is_directory)?;
        if targets.is_empty() {
            continue;
        }
        let block = parsed.stream_map.file_block_index.get(i).copied().flatten();
        match block.and_then(|block| wanted_in_block.get_mut(block)) {
            Some(count) => {
                *count += 1;
                plan.insert(&entry.name, targets);
            }
            // Not stored in any block: a folder or an empty file.
            None if entry.is_directory => make_folders(&targets)?,
            None => {
                pour(&mut io::empty(), &targets, sevenz_time(entry), cancel, done_bytes)?;
            }
        }
    }

    let threads = std::thread::available_parallelism().map_or(1, |n| n.get() as u32);
    for (block, &wanted) in wanted_in_block.iter().enumerate() {
        if wanted == 0 {
            continue;
        }
        if stopped(cancel) {
            return Ok(());
        }
        let mut left = wanted;
        let decoder = sevenz_rust2::BlockDecoder::new(threads, block, &parsed, &password, &mut source);
        decoder
            .for_each_entries(&mut |entry, data| {
                if stopped(cancel) {
                    return Ok(false);
                }
                let Some(targets) = plan.get(entry.name.as_str()) else {
                    // An unwanted file ahead of a wanted one in the same
                    // block: its data has to be decoded to get past it.
                    io::copy(data, &mut io::sink())?;
                    return Ok(true);
                };
                if entry.is_directory {
                    make_folders(targets)?;
                } else if !pour(data, targets, sevenz_time(entry), cancel, done_bytes)? {
                    return Ok(false);
                }
                left = left.saturating_sub(1);
                Ok(left > 0)
            })
            .map_err(sevenz_error_at(archive))?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Rar, through a tool that is installed on the computer
// ---------------------------------------------------------------------------

/// The command-line dialects of the tools that can open a rar.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ToolKind {
    /// UnRAR / Rar from WinRAR, unrar on Linux.
    Unrar,
    /// 7z from 7-Zip, 7z / 7zz on Linux.
    SevenZip,
    BsdTar,
    /// unar, which lists through its companion program lsar.
    Unar,
}

#[derive(Clone, Debug)]
struct Tool {
    kind: ToolKind,
    program: PathBuf,
}

/// Looks for a rar tool: first on PATH, then, on Windows, in the folders
/// WinRAR and 7-Zip install themselves to (neither adds itself to PATH).
fn find_rar_tool() -> Option<Tool> {
    use ToolKind::{BsdTar, SevenZip, Unar, Unrar};
    let on_path: &[(&str, ToolKind)] = if cfg!(windows) {
        &[("UnRAR.exe", Unrar), ("Rar.exe", Unrar), ("7z.exe", SevenZip)]
    } else {
        &[("unrar", Unrar), ("7z", SevenZip), ("7zz", SevenZip), ("bsdtar", BsdTar), ("unar", Unar)]
    };
    // Only absolute PATH entries: a relative one (".", or an empty entry)
    // would mean running whatever program happens to lie in the folder the
    // app was started from.
    let path = std::env::var_os("PATH").unwrap_or_default();
    let folders: Vec<PathBuf> = std::env::split_paths(&path).filter(|folder| folder.is_absolute()).collect();
    for &(name, kind) in on_path {
        if let Some(program) = folders.iter().map(|folder| folder.join(name)).find(|program| program.is_file()) {
            return Some(Tool { kind, program });
        }
    }
    if cfg!(windows) {
        let bases: Vec<PathBuf> = ["ProgramFiles", "ProgramFiles(x86)"].iter().filter_map(std::env::var_os).map(PathBuf::from).collect();
        for (place, kind) in [("WinRAR\\UnRAR.exe", Unrar), ("WinRAR\\Rar.exe", Unrar), ("7-Zip\\7z.exe", SevenZip)] {
            if let Some(program) = bases.iter().map(|base| base.join(place)).find(|program| program.is_file()) {
                return Some(Tool { kind, program });
            }
        }
    }
    None
}

/// The rar tool to use, if there is one. The window may ask on every frame,
/// so the answer is remembered: a tool that was found for good, a miss for a
/// few seconds, so that a tool installed while the app runs is still noticed.
fn rar_tool() -> Option<&'static Tool> {
    static FOUND: OnceLock<Tool> = OnceLock::new();
    static LAST_MISS: Mutex<Option<Instant>> = Mutex::new(None);
    if let Some(tool) = FOUND.get() {
        return Some(tool);
    }
    let mut last_miss = LAST_MISS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if last_miss.is_some_and(|at| at.elapsed() < Duration::from_secs(3)) {
        return None;
    }
    match find_rar_tool() {
        Some(tool) => Some(FOUND.get_or_init(|| tool)),
        None => {
            *last_miss = Some(Instant::now());
            None
        }
    }
}

/// Whether .rar files can be opened on this computer right now.
pub fn rar_tool_available() -> bool {
    rar_tool().is_some()
}

fn missing_rar_tool() -> io::Error {
    other(if cfg!(windows) {
        "Opening .rar files needs WinRAR or 7-Zip to be installed."
    } else {
        "Opening .rar files needs unrar or 7z to be installed."
    })
}

fn need_rar_tool() -> io::Result<&'static Tool> {
    rar_tool().ok_or_else(missing_rar_tool)
}

fn read_all(pipe: Option<impl Read>) -> Vec<u8> {
    let mut bytes = Vec::new();
    if let Some(mut pipe) = pipe {
        let _ = pipe.read_to_end(&mut bytes);
    }
    bytes
}

/// Runs a tool to its end and returns what it printed (only kept when
/// `keep_output` is set; an unpacking tool prints a line per file, which
/// nobody reads). The tool is started directly, never through a shell, so
/// no file name can turn into a command; it gets no input, so it cannot sit
/// waiting for a password; and on Windows it gets no console window.
/// A cancel kills it; the result is then Ok and empty.
fn run(mut command: Command, keep_output: bool, cancel: &AtomicBool) -> io::Result<Vec<u8>> {
    let name = Path::new(command.get_program()).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    command.stdin(Stdio::null()).stdout(if keep_output { Stdio::piped() } else { Stdio::null() }).stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    // The tool may have been uninstalled since it was found.
    let mut child = command.spawn().map_err(|e| if e.kind() == io::ErrorKind::NotFound { missing_rar_tool() } else { e })?;
    let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
    std::thread::scope(|scope| {
        // Both pipes are emptied while the tool runs. A tool whose output
        // nobody takes stops and waits once the pipe is full.
        let stdout = scope.spawn(move || read_all(stdout));
        let stderr = scope.spawn(move || read_all(stderr));
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Ok(Some(status)),
                Ok(None) if stopped(cancel) => break Ok(None),
                Ok(None) => std::thread::sleep(Duration::from_millis(15)),
                Err(e) => break Err(e),
            }
        };
        if !matches!(status, Ok(Some(_))) {
            let _ = child.kill();
            let _ = child.wait();
        }
        let (stdout, stderr) = (stdout.join().unwrap_or_default(), stderr.join().unwrap_or_default());
        match status? {
            None => Ok(Vec::new()),
            Some(status) if status.success() => Ok(stdout),
            Some(status) => {
                // What the tool itself says is the best explanation there is.
                let said = String::from_utf8_lossy(if stderr.trim_ascii().is_empty() { &stdout } else { &stderr }).into_owned();
                let said: Vec<&str> = said.lines().map(str::trim).filter(|line| !line.is_empty()).take(3).collect();
                let said: String = said.join(" ").chars().take(300).collect();
                let said = if said.is_empty() { format!(" ({status})") } else { format!(": {said}") };
                Err(other(format!("{name} could not read this archive{said}")))
            }
        }
    })
}

/// The archive's entries as the tool lists them, names untouched.
fn rar_entries(tool: &Tool, archive: &Path) -> io::Result<Vec<Item>> {
    // An absolute path cannot be mistaken for an option, whatever the file is called.
    let archive = std::path::absolute(archive).unwrap_or_else(|_| archive.to_path_buf());
    let never = AtomicBool::new(false);
    let listing = |command: Command| run(command, true, &never).map(|bytes| String::from_utf8_lossy(&bytes).into_owned());
    let mut command = Command::new(&tool.program);
    let entries = match tool.kind {
        ToolKind::Unrar => {
            // -c- no archive comment, -p- never ask for a password.
            command.args(["l", "-c-", "-p-", "-y"]);
            if cfg!(windows) {
                command.arg("-scf"); // print names as UTF-8, not in the console's code page
            }
            command.arg("--").arg(&archive);
            parse_unrar_list(&listing(command)?)
        }
        ToolKind::SevenZip => {
            // -slt one "Key = Value" per line, -ba no headers.
            command.args(["l", "-slt", "-ba", "-sccUTF-8", "--"]).arg(&archive);
            parse_7z_list(&listing(command)?)
        }
        ToolKind::BsdTar => {
            // Names come from the plain listing, where they are the whole
            // line; the detailed one, same entries in the same order, adds sizes.
            command.arg("-tf").arg(&archive);
            let mut detailed = Command::new(&tool.program);
            detailed.arg("-tvf").arg(&archive);
            parse_bsdtar_list(&listing(command)?, &listing(detailed)?)
        }
        ToolKind::Unar => {
            let mut lsar = Command::new(tool.program.with_file_name("lsar"));
            lsar.arg(&archive);
            parse_lsar_list(&listing(lsar)?)
        }
    };
    // UnRAR reports success even for a file that is no archive at all; it
    // just lists nothing. A real rar that happens to be empty is told apart
    // by the mark every rar file starts with.
    if entries.is_empty() {
        let mut start = [0u8; 6];
        let is_rar = File::open(&archive).and_then(|mut file| file.read_exact(&mut start)).is_ok() && start == *b"Rar!\x1a\x07";
        if !is_rar {
            return Err(other("this file is not a rar archive"));
        }
    }
    Ok(entries)
}

/// The table printed by `unrar l`. Its headings are translated in localised
/// versions of WinRAR, so nothing here looks at words: the rows are the lines
/// between the two rules of dashes, and a row is
/// `attributes  size  date  time  name`.
fn parse_unrar_list(text: &str) -> Vec<Item> {
    let mut items = Vec::new();
    let mut in_table = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("-----") && trimmed.chars().all(|c| c == '-' || c == ' ') {
            in_table = !in_table;
        } else if in_table && let Some(item) = unrar_row(line) {
            items.push(item);
        }
    }
    items
}

fn unrar_row(line: &str) -> Option<Item> {
    // A leading "*" marks an entry that is encrypted.
    let rest = line.trim_start().trim_start_matches('*').trim_start();
    let (attributes, rest) = rest.split_once(' ')?;
    let (size, rest) = rest.trim_start().split_once(' ')?;
    let (date, rest) = rest.trim_start().split_once(' ')?;
    // Two spaces separate the time from the name; any further one is part of the name.
    let (time, name) = rest.trim_start().split_once("  ")?;
    if name.is_empty() {
        return None;
    }
    // "...D..." for archives made on Windows, "drwxr-xr-x" for ones from Unix.
    let is_dir = attributes.starts_with('d') || attributes.contains('D');
    Some(Item { path: name.to_string(), is_dir, size: size.parse().unwrap_or(0), modified: parse_local(date, time) })
}

/// The output of `7z l -slt -ba`: for each entry a block of "Key = Value"
/// lines that starts with its "Path".
fn parse_7z_list(text: &str) -> Vec<Item> {
    let mut items: Vec<Item> = Vec::new();
    for line in text.lines() {
        let Some((key, value)) = line.split_once(" = ") else { continue };
        if key == "Path" {
            items.push(Item { path: value.to_string(), is_dir: false, size: 0, modified: NO_DATE });
            continue;
        }
        let Some(item) = items.last_mut() else { continue };
        match key {
            "Folder" => item.is_dir |= value == "+",
            "Attributes" => item.is_dir |= value.starts_with('D'),
            "Size" => item.size = value.parse().unwrap_or(0),
            "Modified" => item.modified = value.split_once(' ').map_or(NO_DATE, |(date, time)| parse_local(date, time)),
            _ => {}
        }
    }
    items
}

/// `bsdtar -tf` (names) next to `bsdtar -tvf` (the same with details in front,
/// like `ls -l`). Only the size is taken from the details; the date there has
/// no fixed form, so it stays unknown.
fn parse_bsdtar_list(names: &str, detailed: &str) -> Vec<Item> {
    let detailed: Vec<&str> = detailed.lines().collect();
    let mut items = Vec::new();
    for (i, name) in names.lines().enumerate() {
        if name.is_empty() {
            continue;
        }
        // mode, links, owner, group, size, ... and the line must really be about this entry.
        let about_this = detailed.get(i).filter(|line| line.ends_with(name));
        let columns: Vec<&str> = about_this.map(|line| line.split_whitespace().collect()).unwrap_or_default();
        let is_dir = name.ends_with('/') || columns.first().is_some_and(|mode| mode.starts_with('d'));
        let size = columns.get(4).and_then(|size| size.parse().ok()).unwrap_or(0);
        items.push(Item { path: name.to_string(), is_dir, size, modified: NO_DATE });
    }
    items
}

/// The output of `lsar`: a line about the archive, then one name per line,
/// folders with a slash at the end. It tells neither sizes nor dates.
fn parse_lsar_list(text: &str) -> Vec<Item> {
    let names = text.lines().skip(1).filter(|name| !name.is_empty());
    names.map(|name| Item { path: name.to_string(), is_dir: name.ends_with('/'), size: 0, modified: NO_DATE }).collect()
}

/// The archive's entries, after making sure none of them tries to leave it.
/// A tool is expected to refuse such entries itself, but its handling of
/// paths is not ours to vouch for, so an archive that has one is not handed
/// to a tool for unpacking at all.
fn rar_checked_entries(tool: &Tool, archive: &Path) -> io::Result<Vec<Item>> {
    fs::metadata(archive)?;
    let entries = rar_entries(tool, archive)?;
    if entries.iter().any(|entry| escapes(&entry.path)) {
        return Err(other("this archive has entries that point outside of it, so it was not unpacked"));
    }
    Ok(entries)
}

/// Has the tool unpack the whole archive into the folder `into`.
fn rar_unpack_all(tool: &Tool, archive: &Path, into: &Path, cancel: &AtomicBool) -> io::Result<()> {
    let archive = std::path::absolute(archive).unwrap_or_else(|_| archive.to_path_buf());
    let mut command = Command::new(&tool.program);
    match tool.kind {
        ToolKind::Unrar => {
            // -y yes to all questions, -p- never ask for a password, -o+ overwrite
            // (only ever our own, new folder).
            command.args(["x", "-y", "-p-", "-c-", "-o+"]);
            if cfg!(windows) {
                command.arg("-scf");
            }
            // The folder must end in a separator, or it is taken for the
            // name of a file to pick from the archive.
            command.arg("--").arg(&archive).arg(into.join(""));
        }
        ToolKind::SevenZip => {
            let mut output = OsString::from("-o");
            output.push(into);
            command.args(["x", "-y", "-bd", "-sccUTF-8"]).arg(output).arg("--").arg(&archive);
        }
        ToolKind::BsdTar => {
            command.arg("-xf").arg(&archive).arg("-C").arg(into);
        }
        ToolKind::Unar => {
            // -D: straight into the folder, without a wrapping folder of unar's own.
            command.args(["-q", "-f", "-D", "-o"]).arg(into).arg(&archive);
        }
    }
    run(command, false, cancel).map(drop)
}

/// The sizes added up. They are numbers a tool printed about an untrusted
/// file, so an absurd total must not be able to overflow.
fn total_size<'a>(items: impl Iterator<Item = &'a Item>) -> u64 {
    items.fold(0, |sum, item| sum.saturating_add(item.size))
}

fn rar_extract(archive: &Path, dest: &Path, cancel: &AtomicBool, done_bytes: &AtomicU64) -> io::Result<()> {
    let tool = need_rar_tool()?;
    let entries = rar_checked_entries(tool, archive)?;
    fs::create_dir(dest)?;
    rar_unpack_all(tool, archive, dest, cancel)?;
    if !stopped(cancel) {
        // The tool does not report progress in a form worth parsing, so the
        // bytes are counted in one go at the end.
        done_bytes.fetch_add(total_size(entries.iter().filter(|entry| !entry.is_dir)), Ordering::Relaxed);
    }
    Ok(())
}

/// A folder of our own under the system's temp folder. It is deleted again
/// when this value goes away, which also covers every early return on error.
struct TempDir(PathBuf);

impl TempDir {
    fn new() -> io::Result<TempDir> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let stamp = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |since| since.as_nanos());
        for _ in 0..100 {
            let name = format!("blitz-rar-{}-{stamp:x}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
            let path = std::env::temp_dir().join(name);
            // Creating fails if the name is taken, so the folder is certainly
            // new and not one somebody else prepared.
            match private_dir(&path) {
                Ok(()) => return Ok(TempDir(path)),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        Err(other("could not make a temporary folder"))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Creates a new folder that, where the system has such a thing, only the
/// current user can look into: the temp folder is shared on Linux.
fn private_dir(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new().mode(0o700).create(path)
    }
    #[cfg(not(unix))]
    {
        fs::create_dir(path)
    }
}

/// `root` + `inner`, refusing to go through, or end at, a link. The tool may
/// have unpacked links, and following one would lead out of `root`, to files
/// that were never in the archive.
fn unlinked(root: &Path, inner: &str) -> io::Result<PathBuf> {
    let mut path = root.to_path_buf();
    for part in inner.split('/') {
        path.push(part);
        if fs::symlink_metadata(&path)?.file_type().is_symlink() {
            return Err(other(format!("\"{inner}\" is, or lies behind, a link and cannot be unpacked on its own")));
        }
    }
    Ok(path)
}

/// Copies a file or a whole folder. Links and special files are left out:
/// nothing here ever follows a link.
fn copy_tree(from: &Path, to: &Path, cancel: &AtomicBool) -> io::Result<()> {
    let meta = fs::symlink_metadata(from)?;
    if meta.is_dir() {
        fs::create_dir_all(to)?;
        for child in fs::read_dir(from)? {
            if stopped(cancel) {
                return Ok(());
            }
            let child = child?;
            copy_tree(&child.path(), &to.join(child.file_name()), cancel)?;
        }
    } else if meta.is_file() {
        fs::copy(from, to)?;
    }
    Ok(())
}

/// `extract_items` for rar. A tool cannot be trusted to place single entries
/// where we want them, so it unpacks everything into a private temp folder
/// and the selected items are moved from there into `dest`. `roots[i]` is
/// set as soon as the i-th item has its place in `dest`.
fn rar_extract_items(
    archive: &Path,
    picks: &[String],
    dest: &Path,
    roots: &mut [Option<PathBuf>],
    cancel: &AtomicBool,
    done_bytes: &AtomicU64,
) -> io::Result<()> {
    let tool = need_rar_tool()?;
    let items = tidy(rar_checked_entries(tool, archive)?);
    // Only what the listing shows can be asked for. This is checked before
    // the (slow) unpacking, and keeps made-up paths away from the temp folder.
    let listed: HashSet<&str> = items.iter().map(|item| item.path.as_str()).collect();
    if let Some(unknown) = picks.iter().find(|pick| !listed.contains(pick.as_str())) {
        return Err(not_in_archive(unknown));
    }

    let temp = TempDir::new()?;
    rar_unpack_all(tool, archive, &temp.0, cancel)?;
    for (i, pick) in picks.iter().enumerate() {
        if stopped(cancel) {
            break;
        }
        let source = unlinked(&temp.0, pick)?;
        let is_dir = fs::symlink_metadata(&source)?.is_dir();
        let target = reserve(dest, pick.rsplit('/').next().unwrap_or(pick), is_dir)?;
        roots[i] = Some(target.clone());
        // Moving is instant, but only possible within one drive, and only if
        // no other selected item needs this one to stay where it is (the same
        // item selected twice, or a folder together with something inside it).
        let shared = picks.iter().enumerate().any(|(j, other)| j != i && (covers(other, pick) || covers(pick, other)));
        let moved = !shared && {
            if is_dir {
                // A folder cannot be moved onto the empty one that holds its
                // place, so that one makes way first.
                fs::remove_dir(&target)?;
            }
            fs::rename(&source, &target).is_ok()
        };
        if !moved {
            copy_tree(&source, &target, cancel)?;
        }
        let unpacked = items.iter().filter(|item| !item.is_dir && covers(pick, &item.path));
        done_bytes.fetch_add(total_size(unpacked), Ordering::Relaxed);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Packing
// ---------------------------------------------------------------------------

/// The formats Blitz can write, with the ending each gives a new archive.
pub const PACK_FORMATS: [(Format, &str); 3] = [(Format::Zip, ".zip"), (Format::TarGz, ".tar.gz"), (Format::SevenZ, ".7z")];

/// Packs `sources` (files and whole folders) into a new archive at `target`,
/// in the format its name asks for: zip, tar.gz or 7z.
pub fn compress(sources: &[PathBuf], target: &Path, cancel: &AtomicBool, done_bytes: &AtomicU64) -> io::Result<()> {
    let format = format_at(target)?;
    let file = fs::OpenOptions::new().write(true).create_new(true).open(target)?;
    match format {
        Format::Zip => pack_zip(sources, target, file, cancel, done_bytes),
        Format::TarGz => pack_tar_gz(sources, target, file, cancel, done_bytes),
        Format::SevenZ => pack_7z(sources, target, file, cancel, done_bytes),
        Format::Tar | Format::Rar => {
            drop(file);
            let _ = fs::remove_file(target);
            Err(other("Blitz cannot write this kind of archive"))
        }
    }
}

/// Walks `sources` with everything inside them and hands each folder and
/// file to `add` with its name inside the archive ("docs/notes/a.txt").
/// Links and other special files are left out.
fn each_source(sources: &[PathBuf], target: &Path, cancel: &AtomicBool, add: &mut dyn FnMut(&Path, &str, &fs::Metadata) -> io::Result<()>) -> io::Result<()> {
    // (path on disk, name inside the archive)
    let mut pending: Vec<(PathBuf, String)> = sources
        .iter()
        .filter_map(|p| Some((p.clone(), p.file_name()?.to_string_lossy().into_owned())))
        .collect();
    while let Some((path, name)) = pending.pop() {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        if path == target {
            continue; // never pack the archive into itself
        }
        let meta = fs::symlink_metadata(&path)?;
        if meta.is_dir() {
            add(&path, &name, &meta)?;
            for child in fs::read_dir(&path)?.flatten() {
                pending.push((child.path(), format!("{name}/{}", child.file_name().to_string_lossy())));
            }
        } else if meta.is_file() {
            add(&path, &name, &meta)?;
        }
    }
    Ok(())
}

/// A file being read into an archive: counts what has been read, for the
/// progress bar, and stops with an error once the work is cancelled.
struct Counted<'a> {
    file: BufReader<File>,
    done_bytes: &'a AtomicU64,
    cancel: &'a AtomicBool,
}

impl<'a> Counted<'a> {
    fn open(path: &Path, cancel: &'a AtomicBool, done_bytes: &'a AtomicU64) -> io::Result<Self> {
        Ok(Counted { file: BufReader::new(File::open(path)?), done_bytes, cancel })
    }
}

impl Read for Counted<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(other("cancelled"));
        }
        let n = self.file.read(buf)?;
        self.done_bytes.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }
}

/// A cancelled pack is not a failure: the caller removes the half-written archive.
fn unless_cancelled(result: io::Result<()>, cancel: &AtomicBool) -> io::Result<()> {
    if cancel.load(Ordering::Relaxed) { Ok(()) } else { result }
}

fn pack_zip(sources: &[PathBuf], target: &Path, file: File, cancel: &AtomicBool, done_bytes: &AtomicU64) -> io::Result<()> {
    use zip::write::SimpleFileOptions;
    let mut zip = zip::ZipWriter::new(BufWriter::new(file));
    // Files of 4 GB and more need the large-file form of the format.
    let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    let packed = each_source(sources, target, cancel, &mut |path, name, meta| {
        let options = options.last_modified_time(zip_date(meta));
        if meta.is_dir() {
            zip.add_directory(format!("{name}/"), options).map_err(other)?;
        } else {
            zip.start_file(name, options.large_file(meta.len() >= u32::MAX as u64)).map_err(other)?;
            io::copy(&mut Counted::open(path, cancel, done_bytes)?, &mut zip)?;
        }
        Ok(())
    });
    unless_cancelled(packed, cancel)?;
    zip.finish().map_err(other)?;
    Ok(())
}

/// A file's date the way a zip records it: local time, in two-second steps.
fn zip_date(meta: &fs::Metadata) -> zip::DateTime {
    meta.modified().map_or_else(|_| zip::DateTime::default_for_write(), zip_moment)
}

fn zip_moment(moment: SystemTime) -> zip::DateTime {
    use chrono::{Datelike, Timelike};
    let local = chrono::DateTime::<chrono::Local>::from(moment);
    let year = u16::try_from(local.year()).unwrap_or(1980);
    zip::DateTime::from_date_and_time(year, local.month() as u8, local.day() as u8, local.hour() as u8, local.minute() as u8, local.second() as u8)
        .unwrap_or_else(|_| zip::DateTime::default_for_write())
}

// ---------------------------------------------------------------------------
// Changing a zip
// ---------------------------------------------------------------------------

/// One change to the contents of a zip archive. Paths inside the archive are
/// written as `list` gives them.
#[derive(Clone)]
pub enum Change {
    /// Put these files and folders, with all they hold, into `folder` ("" is
    /// the top level). A name that is taken gets a number: "a (2).txt".
    Add { sources: Vec<PathBuf>, folder: String },
    /// Take these items out; a folder goes with everything below it.
    Remove(Vec<String>),
    /// Give the item `from` the path `to`; for a folder, everything below it follows.
    Rename { from: String, to: String },
    /// Make an empty folder.
    NewFolder(String),
}

/// Whether the contents of an archive with this name can be changed.
pub fn can_change(name: &str) -> bool {
    format_of(name) == Some(Format::Zip)
}

/// Applies `change` to the zip `archive`. Returns the paths (inside the
/// archive) of what was added or renamed, for the caller to point at.
///
/// The archive is never written to directly. A new one is put together
/// beside it, the entries that stay copied over as they are (still
/// compressed, still protected), and only once it is complete does it take
/// the place of the old one. An error or a cancel leaves the archive as it was.
pub fn change(archive: &Path, change: &Change, cancel: &AtomicBool, done_bytes: &AtomicU64) -> io::Result<Vec<String>> {
    guarded(|| change_unguarded(archive, change, cancel, done_bytes))
}

fn change_unguarded(archive: &Path, change: &Change, cancel: &AtomicBool, done_bytes: &AtomicU64) -> io::Result<Vec<String>> {
    if format_at(archive)? != Format::Zip {
        return Err(other("only zip archives can be changed"));
    }
    let name = archive.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let draft = archive.with_file_name(format!(".{name}.blitz-{}.tmp", std::process::id()));
    let file = fs::OpenOptions::new().read(true).write(true).create_new(true).open(&draft)?;
    // The reader is closed inside `rewrite_zip`: on Windows a file that is
    // still open cannot be replaced.
    let made = match rewrite_zip(archive, &draft, file, change, cancel, done_bytes) {
        Ok(made) if !stopped(cancel) => made,
        // A cancel may also surface as an error from deep inside the copying.
        _ if stopped(cancel) => {
            let _ = fs::remove_file(&draft);
            return Ok(Vec::new());
        }
        Ok(made) => made,
        Err(e) => {
            let _ = fs::remove_file(&draft);
            return Err(e);
        }
    };
    if let Ok(meta) = fs::metadata(archive) {
        let _ = fs::set_permissions(&draft, meta.permissions());
    }
    // Something may be reading the archive at this very moment (a listing, a
    // virus scanner); that passes, so a refusal is tried again a few times.
    let mut tries = 0;
    loop {
        match fs::rename(&draft, archive) {
            Ok(()) => return Ok(made),
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied && tries < 10 => {
                tries += 1;
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(e) => {
                let _ = fs::remove_file(&draft);
                return Err(e);
            }
        }
    }
}

/// "name (2).ext" for the n-th try at a free name.
fn numbered(name: &str, n: u32) -> String {
    let (stem, ext) = match name.rfind('.') {
        Some(dot) if dot > 0 => name.split_at(dot),
        _ => (name, ""),
    };
    format!("{stem} ({n}){ext}")
}

fn rewrite_zip(archive: &Path, draft: &Path, file: File, change: &Change, cancel: &AtomicBool, done_bytes: &AtomicU64) -> io::Result<Vec<String>> {
    use zip::write::SimpleFileOptions;
    let mut source = File::open(archive)?;
    let contents = crate::zipedit::read(&mut source)?;

    // Each entry's clean path (None for one that would leave the archive:
    // those are carried over untouched) and whether it is a folder.
    let entries: Vec<(Option<String>, bool)> = contents
        .records
        .iter()
        .map(|record| {
            let name = record.name();
            (clean(&name), name.ends_with(['/', '\\']))
        })
        .collect();
    // Every path in use, the folders that are only implied included.
    let mut taken: HashSet<String> = HashSet::new();
    for (path, _) in &entries {
        let Some(path) = path else { continue };
        for end in path.match_indices('/').map(|(slash, _)| slash).chain([path.len()]) {
            taken.insert(path[..end].to_string());
        }
    }
    let proper = |path: &str| clean(path).filter(|c| c == path).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, format!("\"{path}\" is not a path inside an archive")));
    // Whether `path` is `root` itself or something below it.
    let within = |path: &str, root: &str| path.strip_prefix(root).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'));
    let in_the_way = || io::Error::new(io::ErrorKind::AlreadyExists, "something with that name is already in the archive");

    match change {
        Change::Rename { from, to } => {
            proper(to)?;
            if !taken.contains(from) {
                return Err(not_in_archive(from));
            }
            if taken.contains(to) {
                return Err(in_the_way());
            }
        }
        Change::NewFolder(path) => {
            proper(path)?;
            if taken.contains(path) {
                return Err(in_the_way());
            }
        }
        Change::Add { folder, .. } if !folder.is_empty() => {
            proper(folder)?;
        }
        Change::Add { .. } | Change::Remove(_) => {}
    }

    // What is added to a protected archive is protected the same way; adding
    // it readable by anyone, without a word, would be a nasty surprise. So
    // the password must be known, and be the right one.
    let mut secret = None;
    if matches!(change, Change::Add { .. })
        && let Some(protected) = contents.records.iter().find(|record| record.encrypted())
    {
        let password = password_for(archive).ok_or_else(|| locked(archive))?;
        let mut zip = zip::ZipArchive::new(open(archive)?).map_err(other)?;
        match zip.by_name_decrypt(&protected.name(), password.as_bytes()) {
            Ok(_) => {}
            Err(zip::result::ZipError::InvalidPassword) => return Err(locked(archive)),
            Err(e) => return Err(other(e)),
        }
        secret = Some(password);
    }

    // The entries that stay move over as the bytes they are.
    let mut out = crate::zipedit::Splice::new(file);
    for (record, (path, is_dir)) in contents.records.iter().zip(&entries) {
        if stopped(cancel) {
            return Ok(Vec::new());
        }
        let renamed = match (change, path) {
            (Change::Remove(gone), Some(path)) if gone.iter().any(|root| within(path, root)) => continue,
            (Change::Rename { from, to }, Some(path)) if within(path, from) => Some(format!("{to}{}{}", &path[from.len()..], if *is_dir { "/" } else { "" })),
            _ => None,
        };
        out.copy(&mut source, record, renamed.as_deref(), cancel, done_bytes)?;
    }
    drop(source);

    // What is new is written behind them by the zip library.
    let plain = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    let mut made = Vec::new();
    match change {
        Change::Remove(_) => {}
        Change::Rename { to, .. } => made.push(to.clone()),
        Change::NewFolder(path) => {
            out.append_with(|file| {
                let mut zip = zip::ZipWriter::new(BufWriter::new(file));
                zip.add_directory(format!("{path}/"), plain.last_modified_time(zip_moment(SystemTime::now()))).map_err(other)?;
                zip.finish().map_err(other)?.flush()
            })?;
            made.push(path.clone());
        }
        Change::Add { sources, folder } => {
            let prefix = if folder.is_empty() { String::new() } else { format!("{folder}/") };
            out.append_with(|file| {
                let mut zip = zip::ZipWriter::new(BufWriter::new(file));
                for source in sources {
                    let Some(name) = source.file_name().map(|n| n.to_string_lossy().into_owned()) else { continue };
                    if source == archive || !fs::symlink_metadata(source).is_ok_and(|meta| meta.is_dir() || meta.is_file()) {
                        continue;
                    }
                    // A free name for the item itself; what is below it keeps its names.
                    let mut landing = format!("{prefix}{name}");
                    let mut n = 2;
                    while taken.contains(&landing) {
                        landing = format!("{prefix}{}", numbered(&name, n));
                        n += 1;
                    }
                    taken.insert(landing.clone());
                    let packed = each_source(std::slice::from_ref(source), archive, cancel, &mut |path, inner, meta| {
                        if path == draft {
                            return Ok(()); // the archive being written is not part of what goes into it
                        }
                        let inner = format!("{landing}{}", &inner[name.len()..]);
                        let options = plain.last_modified_time(zip_date(meta));
                        if meta.is_dir() {
                            zip.add_directory(format!("{inner}/"), options).map_err(other)?;
                        } else {
                            let options = options.large_file(meta.len() >= u32::MAX as u64);
                            match &secret {
                                Some(password) => zip.start_file(inner, options.with_aes_encryption(zip::AesMode::Aes256, password)),
                                None => zip.start_file(inner, options),
                            }
                            .map_err(other)?;
                            io::copy(&mut Counted::open(path, cancel, done_bytes)?, &mut zip)?;
                        }
                        Ok(())
                    });
                    packed?;
                    made.push(landing);
                }
                zip.finish().map_err(other)?.flush()
            })?;
        }
    }
    out.finish(&contents.comment)?;
    Ok(made)
}

fn pack_tar_gz(sources: &[PathBuf], target: &Path, file: File, cancel: &AtomicBool, done_bytes: &AtomicU64) -> io::Result<()> {
    let packer = flate2::write::GzEncoder::new(BufWriter::new(file), flate2::Compression::default());
    let mut tar = tar::Builder::new(packer);
    let packed = each_source(sources, target, cancel, &mut |path, name, meta| {
        let mut header = tar::Header::new_gnu();
        header.set_metadata(meta);
        if meta.is_dir() {
            tar.append_data(&mut header, format!("{name}/"), io::empty())
        } else {
            tar.append_data(&mut header, name, Counted::open(path, cancel, done_bytes)?)
        }
    });
    unless_cancelled(packed, cancel)?;
    tar.into_inner()?.finish()?.flush()
}

fn pack_7z(sources: &[PathBuf], target: &Path, file: File, cancel: &AtomicBool, done_bytes: &AtomicU64) -> io::Result<()> {
    use sevenz_rust2::{ArchiveEntry, ArchiveWriter};
    let mut writer = ArchiveWriter::new(file).map_err(sevenz_error)?;
    let packed = each_source(sources, target, cancel, &mut |path, name, meta| {
        let entry = ArchiveEntry::from_path(path, name.to_string());
        if meta.is_dir() {
            writer.push_archive_entry(entry, None::<&[u8]>).map_err(sevenz_error)?;
        } else {
            writer.push_archive_entry(entry, Some(Counted::open(path, cancel, done_bytes)?)).map_err(sevenz_error)?;
        }
        Ok(())
    });
    unless_cancelled(packed, cancel)?;
    writer.finish()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A time stamp given to test entries (2023-11-14, in Unix seconds).
    const STAMP: u64 = 1_700_000_000;

    /// A fresh, empty folder for one test.
    fn scratch(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("blitz-arc-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn flags() -> (AtomicBool, AtomicU64) {
        (AtomicBool::new(false), AtomicU64::new(0))
    }

    fn strings(paths: &[&str]) -> Vec<String> {
        paths.iter().map(|p| p.to_string()).collect()
    }

    /// Everything below `root`, sorted, '/'-separated, folders marked with a
    /// slash at the end. Comparing this against the full expected content is
    /// how the tests prove that nothing was written anywhere else.
    fn tree(root: &Path) -> Vec<String> {
        fn walk(root: &Path, dir: &Path, out: &mut Vec<String>) {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                let relative = path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
                if path.is_dir() {
                    out.push(format!("{relative}/"));
                    walk(root, &path, out);
                } else {
                    out.push(relative);
                }
            }
        }
        let mut out = Vec::new();
        walk(root, root, &mut out);
        out.sort();
        out
    }

    const NOTHING: [&str; 0] = [];

    fn sorted_paths(items: &[Item]) -> Vec<&str> {
        let mut paths: Vec<&str> = items.iter().map(|item| item.path.as_str()).collect();
        paths.sort();
        paths
    }

    fn item<'a>(items: &'a [Item], path: &str) -> &'a Item {
        items.iter().find(|item| item.path == path).unwrap_or_else(|| panic!("{path} is not listed"))
    }

    /// What `list` promises about any archive: every path once, and every
    /// item's parent listed, as a folder, before the item.
    fn assert_well_formed(items: &[Item]) {
        for (at, item) in items.iter().enumerate() {
            assert_eq!(items.iter().filter(|other| other.path == item.path).count(), 1, "{} is listed twice", item.path);
            assert_eq!(clean(&item.path).as_deref(), Some(item.path.as_str()));
            if let Some((parent, _)) = item.path.rsplit_once('/') {
                let parent_at = items.iter().position(|other| other.path == parent).unwrap_or_else(|| panic!("{parent} is missing"));
                assert!(parent_at < at && items[parent_at].is_dir, "{parent} must be a folder listed before {}", item.path);
            }
            if item.is_dir {
                assert_eq!(item.size, 0);
            }
        }
    }

    /// Builds a zip. A name ending in '/' becomes a folder entry. Names are
    /// stored exactly as given, which is how "../evil.txt" gets in.
    fn make_zip(path: &Path, entries: &[(&str, &[u8])]) {
        let mut zip = zip::ZipWriter::new(File::create(path).unwrap());
        let options = zip::write::SimpleFileOptions::default();
        for (name, data) in entries {
            if name.ends_with('/') {
                zip.add_directory(*name, options).unwrap();
            } else {
                zip.start_file(*name, options).unwrap();
                zip.write_all(data).unwrap();
            }
        }
        zip.finish().unwrap();
        let stored = zip::ZipArchive::new(File::open(path).unwrap()).unwrap();
        let stored: Vec<&str> = stored.file_names().collect();
        for (name, _) in entries {
            assert!(stored.contains(name), "the zip writer changed the name {name}");
        }
    }

    /// Builds a tar, each header filled in by hand: the tar crate's own
    /// `set_path` would refuse a name like "../evil.txt". For a link, `data`
    /// is where it points.
    fn make_tar(entries: &[(&str, tar::EntryType, &[u8])]) -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());
        for (name, kind, data) in entries {
            let mut header = tar::Header::new_gnu();
            header.as_old_mut().name[..name.len()].copy_from_slice(name.as_bytes());
            header.set_entry_type(*kind);
            header.set_mode(0o644);
            header.set_mtime(STAMP);
            let mut body: &[u8] = data;
            if *kind == tar::EntryType::Symlink {
                header.as_old_mut().linkname[..data.len()].copy_from_slice(data);
                body = &[];
            }
            header.set_size(body.len() as u64);
            header.set_cksum();
            builder.append(&header, body).unwrap();
        }
        let bytes = builder.into_inner().unwrap();
        let mut written = tar::Archive::new(&bytes[..]);
        let stored: Vec<Vec<u8>> = written.entries().unwrap().map(|entry| entry.unwrap().path_bytes().into_owned()).collect();
        let given: Vec<&[u8]> = entries.iter().map(|(name, _, _)| name.as_bytes()).collect();
        assert_eq!(stored, given, "the tar does not hold the names as given");
        bytes
    }

    fn gzip(bytes: &[u8]) -> Vec<u8> {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(bytes).unwrap();
        encoder.finish().unwrap()
    }

    /// Builds a 7z: `files` each in a block of their own, `solid` together in
    /// one block (so that one cannot be read without the ones before it).
    /// A name ending in '/' becomes a folder, `None` an empty file.
    fn make_7z(path: &Path, files: &[(&str, Option<&[u8]>)], solid: &[(&str, &[u8])]) {
        use sevenz_rust2::{ArchiveEntry, ArchiveWriter, NtTime};
        let dated = |name: &str| {
            let mut entry = ArchiveEntry::new_file(name);
            entry.has_last_modified_date = true;
            entry.last_modified_date = NtTime::new((STAMP + 11_644_473_600) * 10_000_000);
            entry
        };
        let mut writer = ArchiveWriter::create(path).unwrap();
        for (name, data) in files {
            match name.strip_suffix('/') {
                Some(folder) => writer.push_archive_entry(ArchiveEntry::new_directory(folder), None::<&[u8]>).unwrap(),
                None => writer.push_archive_entry(dated(name), *data).unwrap(),
            };
        }
        if !solid.is_empty() {
            let entries = solid.iter().map(|(name, _)| dated(name)).collect();
            let readers = solid.iter().map(|(_, data)| (*data).into()).collect();
            writer.push_archive_entries(entries, readers).unwrap();
        }
        writer.finish().unwrap();
        let written = sevenz_rust2::Archive::read(&mut File::open(path).unwrap(), &sevenz_rust2::Password::empty()).unwrap();
        for name in files.iter().map(|(name, _)| name.trim_end_matches('/')).chain(solid.iter().map(|(name, _)| *name)) {
            assert!(written.files.iter().any(|entry| entry.name == name), "the 7z writer changed the name {name}");
        }
    }

    #[test]
    fn names() {
        assert_eq!(format_of("A.ZIP"), Some(Format::Zip));
        assert_eq!(format_of("x.tar.gz"), Some(Format::TarGz));
        assert_eq!(format_of("x.tgz"), Some(Format::TarGz));
        assert_eq!(format_of("x.tar"), Some(Format::Tar));
        assert_eq!(format_of("x.7z"), Some(Format::SevenZ));
        assert_eq!(format_of("Old Stuff.RAR"), Some(Format::Rar));
        assert_eq!(format_of("x.7zip"), None);
        assert_eq!(format_of("rar"), None);
        assert_eq!(base_name("photos.tar.gz"), "photos");
        assert_eq!(base_name("My Docs.zip"), "My Docs");
        assert_eq!(base_name(".zip"), ".zip");
        assert_eq!(base_name("backup.7z"), "backup");
        assert_eq!(base_name("Old Stuff.RAR"), "Old Stuff");
        assert_eq!(base_name(".7z"), ".7z");
        assert_eq!(base_name(".rar"), ".rar");
    }

    #[test]
    fn entry_names_are_cleaned_or_refused() {
        assert_eq!(clean("a/b.txt").as_deref(), Some("a/b.txt"));
        assert_eq!(clean("./a//b/./c/").as_deref(), Some("a/b/c"));
        assert_eq!(clean("a\\b.txt").as_deref(), Some("a/b.txt"));
        assert_eq!(clean("...").as_deref(), Some("..."));
        assert_eq!(clean("a..b/c..").as_deref(), Some("a..b/c.."));
        for escaping in ["../x", "a/../x", "a/..", "..", "/x", "//x", "\\x", "..\\x", "a\\..\\..\\x", "\\\\server\\share\\x"] {
            assert_eq!(clean(escaping), None, "{escaping}");
            assert!(escapes(escaping), "{escaping}");
        }
        for nothing in ["", ".", "./"] {
            assert_eq!(clean(nothing), None, "{nothing:?}");
        }
        assert_eq!(clean("a\0b"), None);
        if cfg!(windows) {
            assert_eq!(clean("C:\\x"), None);
            assert_eq!(clean("C:x"), None);
            assert_eq!(clean("a/b:stream"), None);
        }
        assert!(covers("a/b", "a/b") && covers("a/b", "a/b/c") && !covers("a/b", "a/bc") && !covers("a/b", "a"));
    }

    #[test]
    fn dates_from_text() {
        use chrono::TimeZone;
        let shown = |unix: i64| chrono::Local.timestamp_opt(unix, 0).unwrap().format("%Y-%m-%d %H:%M:%S").to_string();
        assert_eq!(shown(parse_local("2024-05-17", "09:30")), "2024-05-17 09:30:00");
        assert_eq!(shown(parse_local("2024-05-17", "09:30:15")), "2024-05-17 09:30:15");
        assert_eq!(shown(parse_local("2024-05-17", "09:30:15,178631000")), "2024-05-17 09:30:15");
        assert_eq!(shown(parse_local("2024-05-17", "09:30:15.1786310")), "2024-05-17 09:30:15");
        assert_eq!(parse_local("????-??-??", "??:??"), NO_DATE);
        assert_eq!(parse_local("2024-13-40", "09:30"), NO_DATE);
        assert_eq!(parse_local("", ""), NO_DATE);
    }

    #[test]
    fn changing_a_zip() {
        use std::io::Write as _;
        let d = std::env::temp_dir().join(format!("blitz-change-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(d.join("in/photos/2024")).unwrap();
        fs::write(d.join("in/photos/2024/a.jpg"), vec![7u8; 30_000]).unwrap();
        fs::write(d.join("in/notes.txt"), "the notes").unwrap();
        fs::write(d.join("in/more.txt"), "more").unwrap();
        let (cancel, bytes) = (AtomicBool::new(false), AtomicU64::new(0));
        let archive = d.join("pack.zip");
        compress(&[d.join("in/photos"), d.join("in/notes.txt")], &archive, &cancel, &bytes).unwrap();
        assert!(can_change("pack.zip") && !can_change("pack.7z") && !can_change("pack.tar.gz"));
        let paths = |archive: &Path| list(archive).unwrap().into_iter().map(|item| item.path).collect::<HashSet<String>>();
        let set = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<HashSet<String>>();
        let read = |inner: &str| {
            let out = d.join(format!("out-{}", inner.replace('/', "_")));
            let _ = fs::remove_dir_all(&out);
            fs::create_dir_all(&out).unwrap();
            let made = extract_items(&archive, &[inner.to_string()], &out, &cancel, &bytes).unwrap();
            fs::read(&made[0]).unwrap()
        };

        // The date of a packed file is its own, not the day it was packed.
        let listed = list(&archive).unwrap();
        let on_disk = fs::metadata(d.join("in/notes.txt")).unwrap().modified().unwrap().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_secs() as i64;
        assert!((item(&listed, "notes.txt").modified - on_disk).abs() <= 2);

        // Adding: into a folder, and a name that is taken gets a number.
        let made = change(&archive, &Change::Add { sources: vec![d.join("in/more.txt")], folder: "photos".into() }, &cancel, &bytes).unwrap();
        assert_eq!(made, ["photos/more.txt"]);
        let made = change(&archive, &Change::Add { sources: vec![d.join("in/notes.txt"), d.join("in/photos")], folder: String::new() }, &cancel, &bytes).unwrap();
        assert_eq!(made, ["notes (2).txt", "photos (2)"]);
        assert_eq!(
            paths(&archive),
            set(&["photos", "photos/2024", "photos/2024/a.jpg", "photos/more.txt", "notes.txt", "notes (2).txt", "photos (2)", "photos (2)/2024", "photos (2)/2024/a.jpg"])
        );
        assert_eq!(read("photos (2)/2024/a.jpg"), vec![7u8; 30_000]);
        assert_eq!(read("notes.txt"), b"the notes");

        // Renaming a folder takes along what is in it; a taken name is refused.
        change(&archive, &Change::Rename { from: "photos".into(), to: "pictures".into() }, &cancel, &bytes).unwrap();
        change(&archive, &Change::Rename { from: "pictures/2024/a.jpg".into(), to: "pictures/2024/first.jpg".into() }, &cancel, &bytes).unwrap();
        assert!(change(&archive, &Change::Rename { from: "notes.txt".into(), to: "pictures".into() }, &cancel, &bytes).is_err());
        assert!(change(&archive, &Change::Rename { from: "nothing".into(), to: "x".into() }, &cancel, &bytes).is_err());
        assert!(change(&archive, &Change::Rename { from: "notes.txt".into(), to: "../out.txt".into() }, &cancel, &bytes).is_err());
        assert_eq!(read("pictures/2024/first.jpg"), vec![7u8; 30_000]);

        // A new folder, and taking things out.
        change(&archive, &Change::NewFolder("pictures/empty".into()), &cancel, &bytes).unwrap();
        assert!(change(&archive, &Change::NewFolder("pictures/empty".into()), &cancel, &bytes).is_err());
        change(&archive, &Change::Remove(vec!["photos (2)".into(), "notes.txt".into()]), &cancel, &bytes).unwrap();
        assert_eq!(paths(&archive), set(&["pictures", "pictures/2024", "pictures/2024/first.jpg", "pictures/more.txt", "pictures/empty", "notes (2).txt"]));

        // A cancelled change leaves the archive as it was, and no draft beside it.
        let before = fs::read(&archive).unwrap();
        cancel.store(true, Ordering::Relaxed);
        change(&archive, &Change::Remove(vec!["pictures".into()]), &cancel, &bytes).unwrap();
        cancel.store(false, Ordering::Relaxed);
        assert_eq!(fs::read(&archive).unwrap(), before);
        assert_eq!(fs::read_dir(&d).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().ends_with(".tmp")).count(), 0);

        // In a protected zip the files that stay remain protected, and what is
        // added is protected with the same password, which has to be known.
        let locked_zip = d.join("locked.zip");
        let mut zip = zip::ZipWriter::new(File::create(&locked_zip).unwrap());
        zip.start_file("secret.txt", zip::write::SimpleFileOptions::default().with_aes_encryption(zip::AesMode::Aes256, "sesame")).unwrap();
        zip.write_all(b"hidden").unwrap();
        zip.finish().unwrap();
        let add = Change::Add { sources: vec![d.join("in/more.txt")], folder: String::new() };
        assert_eq!(wants_password(&change(&locked_zip, &add, &cancel, &bytes).unwrap_err().to_string()), Some(false));
        set_password(&locked_zip, "wrong");
        assert_eq!(wants_password(&change(&locked_zip, &add, &cancel, &bytes).unwrap_err().to_string()), Some(true));
        set_password(&locked_zip, "sesame");
        change(&locked_zip, &add, &cancel, &bytes).unwrap();
        change(&locked_zip, &Change::Rename { from: "secret.txt".into(), to: "kept.txt".into() }, &cancel, &bytes).unwrap();
        let mut zip = zip::ZipArchive::new(File::open(&locked_zip).unwrap()).unwrap();
        for name in ["kept.txt", "more.txt"] {
            let index = zip.index_for_name(name).unwrap();
            assert!(zip.by_index_raw(index).unwrap().encrypted(), "{name}");
        }
        let mut text = String::new();
        zip.by_name_decrypt("kept.txt", b"sesame").unwrap().read_to_string(&mut text).unwrap();
        assert_eq!(text, "hidden");
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn archives_with_a_password() {
        use std::io::Write as _;
        use zip::unstable::write::FileOptionsExt as _;
        let d = std::env::temp_dir().join(format!("blitz-locked-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        let (cancel, bytes) = (AtomicBool::new(false), AtomicU64::new(0));
        let body = vec![5u8; 40_000];

        // Two zips, one for each kind of protection the format has, and a 7z
        // that hides its names as well.
        let modern = d.join("modern.zip");
        let old = d.join("old.zip");
        for (path, aes) in [(&modern, true), (&old, false)] {
            let mut zip = zip::ZipWriter::new(File::create(path).unwrap());
            let plain = zip::write::SimpleFileOptions::default();
            let secret = if aes { plain.with_aes_encryption(zip::AesMode::Aes256, "sesame") } else { plain.with_deprecated_encryption(b"sesame") };
            zip.start_file("open.txt", plain).unwrap();
            zip.write_all(b"anyone").unwrap();
            zip.start_file("docs/secret.bin", secret).unwrap();
            zip.write_all(&body).unwrap();
            zip.finish().unwrap();
        }
        let seven = d.join("hidden.7z");
        {
            use sevenz_rust2::encoder_options::AesEncoderOptions;
            use sevenz_rust2::{ArchiveEntry, ArchiveWriter, EncoderMethod, Password};
            let mut writer = ArchiveWriter::create(&seven).unwrap();
            writer.set_content_methods(vec![AesEncoderOptions::new(Password::new("sesame")).into(), EncoderMethod::LZMA2.into()]);
            writer.set_encrypt_header(true);
            writer.push_archive_entry(ArchiveEntry::new_file("docs/secret.bin"), Some(&body[..])).unwrap();
            writer.finish().unwrap();
        }

        let why = |e: io::Error| wants_password(&e.to_string());
        for archive in [&modern, &old, &seven] {
            let name = archive.file_name().unwrap().to_string_lossy().into_owned();
            let is_zip = name.ends_with(".zip");
            // A zip shows its names to anyone; this 7z shows nothing without the password.
            if is_zip {
                assert_eq!(sorted_paths(&list(archive).unwrap()), ["docs", "docs/secret.bin", "open.txt"]);
            } else {
                assert_eq!(why(list(archive).unwrap_err()), Some(false), "{name}");
            }

            // No password: asked for one, and nothing is left behind.
            let out = d.join(format!("out-{name}"));
            assert_eq!(why(extract(archive, &out, &cancel, &bytes).unwrap_err()), Some(false), "{name}");
            assert!(!out.exists(), "{name}: nothing stays of an unpacking that stopped at the password");
            fs::create_dir_all(&out).unwrap();
            assert_eq!(why(extract_items(archive, &["docs/secret.bin".to_string()], &out, &cancel, &bytes).unwrap_err()), Some(false), "{name}");
            assert!(!out.join("secret.bin").exists(), "{name}");
            if is_zip {
                // A file that is not protected comes out all the same.
                let made = extract_items(archive, &["open.txt".to_string()], &out, &cancel, &bytes).unwrap();
                assert_eq!(fs::read_to_string(&made[0]).unwrap(), "anyone");
            }

            // The wrong one is told apart from none at all.
            set_password(archive, "sesam");
            assert_eq!(why(extract_items(archive, &["docs/secret.bin".to_string()], &out, &cancel, &bytes).unwrap_err()), Some(true), "{name}");
            assert!(!out.join("secret.bin").exists(), "{name}");

            // The right one opens it.
            set_password(archive, "sesame");
            assert_eq!(sorted_paths(&list(archive).unwrap()).last().copied(), Some(if is_zip { "open.txt" } else { "docs/secret.bin" }));
            let made = extract_items(archive, &["docs/secret.bin".to_string()], &out, &cancel, &bytes).unwrap();
            assert_eq!(fs::read(&made[0]).unwrap(), body, "{name}");
            let whole = d.join(format!("whole-{name}"));
            extract(archive, &whole, &cancel, &bytes).unwrap();
            assert_eq!(fs::read(whole.join("docs/secret.bin")).unwrap(), body, "{name}");
        }
        assert_eq!(wants_password("Could not read the folder: access denied"), None);
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn tar_gz_and_7z_round_trips() {
        for ending in ["tar.gz", "7z"] {
            let d = std::env::temp_dir().join(format!("blitz-pack-{ending}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&d);
            fs::create_dir_all(d.join("in/sub/empty")).unwrap();
            fs::write(d.join("in/a.txt"), "alpha").unwrap();
            fs::write(d.join("in/sub/b.bin"), vec![9u8; 70_000]).unwrap();
            fs::write(d.join("in/none"), "").unwrap();
            fs::write(d.join("loose.txt"), "loose").unwrap();
            let (cancel, bytes) = (AtomicBool::new(false), AtomicU64::new(0));

            let packed = d.join(format!("out.{ending}"));
            compress(&[d.join("in"), d.join("loose.txt")], &packed, &cancel, &bytes).unwrap();
            assert_eq!(bytes.load(Ordering::Relaxed), 5 + 70_000 + 5, "{ending}");
            // Never over an archive that is already there.
            assert!(compress(&[d.join("loose.txt")], &packed, &cancel, &bytes).is_err());

            let items = list(&packed).unwrap();
            assert_well_formed(&items);
            assert_eq!(sorted_paths(&items), ["in", "in/a.txt", "in/none", "in/sub", "in/sub/b.bin", "in/sub/empty", "loose.txt"], "{ending}");

            let out = d.join("unpacked");
            extract(&packed, &out, &cancel, &bytes).unwrap();
            assert_eq!(fs::read_to_string(out.join("in/a.txt")).unwrap(), "alpha");
            assert_eq!(fs::read(out.join("in/sub/b.bin")).unwrap(), vec![9u8; 70_000]);
            assert_eq!(fs::read(out.join("in/none")).unwrap().len(), 0);
            assert!(out.join("in/sub/empty").is_dir(), "{ending}");
            assert_eq!(fs::read_to_string(out.join("loose.txt")).unwrap(), "loose");

            // A cancelled pack is reported as done; the caller removes what was written.
            let stopped = AtomicBool::new(true);
            let half = d.join(format!("half.{ending}"));
            assert!(compress(&[d.join("in")], &half, &stopped, &bytes).is_ok());
            fs::remove_dir_all(&d).unwrap();
        }
        // A format that cannot be written leaves no file behind.
        let d = std::env::temp_dir().join(format!("blitz-pack-none-{}", std::process::id()));
        fs::create_dir_all(&d).unwrap();
        let (cancel, bytes) = (AtomicBool::new(false), AtomicU64::new(0));
        assert!(compress(&[d.clone()], &d.join("out.rar"), &cancel, &bytes).is_err());
        assert!(!d.join("out.rar").exists());
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn zip_round_trip() {
        let d = std::env::temp_dir().join(format!("blitz-zip-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(d.join("in/sub/empty")).unwrap();
        fs::write(d.join("in/a.txt"), "alpha").unwrap();
        fs::write(d.join("in/sub/b.bin"), vec![9u8; 70_000]).unwrap();
        fs::write(d.join("loose.txt"), "loose").unwrap();
        let (cancel, bytes) = (AtomicBool::new(false), AtomicU64::new(0));

        let zip_path = d.join("out.zip");
        compress(&[d.join("in"), d.join("loose.txt")], &zip_path, &cancel, &bytes).unwrap();
        assert_eq!(bytes.load(Ordering::Relaxed), 5 + 70_000 + 5);
        // Compressing never overwrites an existing archive.
        assert!(compress(&[d.join("loose.txt")], &zip_path, &cancel, &bytes).is_err());

        let out = d.join("unpacked");
        extract(&zip_path, &out, &cancel, &bytes).unwrap();
        assert_eq!(fs::read_to_string(out.join("in/a.txt")).unwrap(), "alpha");
        assert_eq!(fs::read(out.join("in/sub/b.bin")).unwrap().len(), 70_000);
        assert!(out.join("in/sub/empty").is_dir());
        assert_eq!(fs::read_to_string(out.join("loose.txt")).unwrap(), "loose");
        assert_eq!(bytes.load(Ordering::Relaxed), 2 * (5 + 70_000 + 5));

        // What was packed is also what the listing shows.
        let items = list(&zip_path).unwrap();
        assert_well_formed(&items);
        assert_eq!(sorted_paths(&items), ["in", "in/a.txt", "in/sub", "in/sub/b.bin", "in/sub/empty", "loose.txt"]);
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn tar_gz_extracts() {
        let d = std::env::temp_dir().join(format!("blitz-tgz-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(d.join("in")).unwrap();
        fs::write(d.join("in/note.txt"), "tarred").unwrap();
        let archive = d.join("pack.tar.gz");
        {
            let gz = flate2::write::GzEncoder::new(File::create(&archive).unwrap(), flate2::Compression::default());
            let mut tar = tar::Builder::new(gz);
            tar.append_dir_all("in", d.join("in")).unwrap();
            tar.into_inner().unwrap().finish().unwrap();
        }
        let out = d.join("out");
        let (cancel, bytes) = flags();
        extract(&archive, &out, &cancel, &bytes).unwrap();
        assert_eq!(fs::read_to_string(out.join("in/note.txt")).unwrap(), "tarred");
        assert_eq!(bytes.load(Ordering::Relaxed), 6);
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_broken_archive_is_an_error_and_leaves_nothing() {
        let d = scratch("broken");
        let (cancel, bytes) = flags();
        for name in ["broken.zip", "broken.tar", "broken.tar.gz", "broken.7z"] {
            let archive = d.join(name);
            fs::write(&archive, b"this is not an archive, whatever its name says, not even a little bit").unwrap();
            assert!(list(&archive).is_err(), "{name}");
            assert!(extract(&archive, &d.join("out"), &cancel, &bytes).is_err(), "{name}");
            assert!(extract_items(&archive, &strings(&["a.txt"]), &d, &cancel, &bytes).is_err(), "{name}");
            fs::remove_file(&archive).unwrap();
            assert_eq!(tree(&d), NOTHING, "{name}");
        }
        assert!(list(&d.join("missing.zip")).is_err());
        assert!(list(&d.join("notes.txt")).is_err());
        fs::remove_dir_all(&d).unwrap();
    }

    /// The zip most tests look into. "docs" and "docs/img" have no entry of
    /// their own; "empty" has nothing but its own.
    fn sample_zip(path: &Path) {
        let big = vec![7u8; 70_000];
        make_zip(path, &[("docs/img/a.png", b"png"), ("docs/img/b.png", &big), ("docs/readme.txt", b"hello"), ("empty/", b""), ("top.txt", b"top")]);
    }

    #[test]
    fn list_zip_adds_implied_folders() {
        let d = scratch("list-zip");
        let archive = d.join("sample.zip");
        sample_zip(&archive);
        let items = list(&archive).unwrap();
        assert_well_formed(&items);
        assert_eq!(sorted_paths(&items), ["docs", "docs/img", "docs/img/a.png", "docs/img/b.png", "docs/readme.txt", "empty", "top.txt"]);
        // Folders nobody wrote an entry for: no size, no date.
        assert_eq!(item(&items, "docs"), &Item { path: "docs".into(), is_dir: true, size: 0, modified: i64::MIN });
        assert_eq!(item(&items, "docs/img"), &Item { path: "docs/img".into(), is_dir: true, size: 0, modified: i64::MIN });
        assert!(item(&items, "empty").is_dir);
        for (path, size) in [("docs/img/a.png", 3), ("docs/img/b.png", 70_000), ("docs/readme.txt", 5), ("top.txt", 3)] {
            let file = item(&items, path);
            assert!(!file.is_dir && file.size == size && file.modified != i64::MIN, "{file:?}");
        }
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn extract_items_from_zip() {
        let d = scratch("items-zip");
        let archive = d.join("sample.zip");
        sample_zip(&archive);
        let dest = d.join("dest");
        fs::create_dir(&dest).unwrap();
        let (cancel, bytes) = flags();

        // A single nested file lands directly in `dest`, without its folders.
        let made = extract_items(&archive, &strings(&["docs/img/a.png"]), &dest, &cancel, &bytes).unwrap();
        assert_eq!(made, [dest.join("a.png")]);
        assert_eq!(tree(&dest), ["a.png"]);
        assert_eq!(fs::read(dest.join("a.png")).unwrap(), b"png");
        assert_eq!(bytes.load(Ordering::Relaxed), 3);

        // A folder brings everything below it, under its own name.
        let made = extract_items(&archive, &strings(&["docs/img"]), &dest, &cancel, &bytes).unwrap();
        assert_eq!(made, [dest.join("img")]);
        assert_eq!(tree(&dest), ["a.png", "img/", "img/a.png", "img/b.png"]);
        assert_eq!(fs::read(dest.join("img/b.png")).unwrap(), vec![7u8; 70_000]);
        assert_eq!(bytes.load(Ordering::Relaxed), 3 + 3 + 70_000);

        // Nothing is overwritten: a taken name gets a number, for files and
        // folders alike, and the result comes in the order asked for.
        fs::write(dest.join("a.png"), "mine").unwrap();
        fs::write(dest.join("img/a.png"), "mine too").unwrap();
        let made = extract_items(&archive, &strings(&["docs/img", "docs/img/a.png", "top.txt"]), &dest, &cancel, &bytes).unwrap();
        assert_eq!(made, [dest.join("img (2)"), dest.join("a (2).png"), dest.join("top.txt")]);
        assert_eq!(tree(&dest), ["a (2).png", "a.png", "img (2)/", "img (2)/a.png", "img (2)/b.png", "img/", "img/a.png", "img/b.png", "top.txt"]);
        assert_eq!(fs::read_to_string(dest.join("a.png")).unwrap(), "mine");
        assert_eq!(fs::read_to_string(dest.join("img/a.png")).unwrap(), "mine too");
        assert_eq!(fs::read(dest.join("a (2).png")).unwrap(), b"png");
        assert_eq!(fs::read(dest.join("img (2)/a.png")).unwrap(), b"png");
        let made = extract_items(&archive, &strings(&["top.txt", "docs/img/a.png"]), &dest, &cancel, &bytes).unwrap();
        assert_eq!(made, [dest.join("top (2).txt"), dest.join("a (3).png")]);
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn extract_items_special_selections() {
        let d = scratch("items-special");
        let archive = d.join("sample.zip");
        sample_zip(&archive);
        let (cancel, bytes) = flags();
        let dest = |name: &str| {
            let dest = d.join(name);
            fs::create_dir(&dest).unwrap();
            dest
        };

        // A folder that exists only through the paths of its files, and one
        // that is nothing but its own entry.
        let implied = dest("implied");
        let made = extract_items(&archive, &strings(&["docs", "empty"]), &implied, &cancel, &bytes).unwrap();
        assert_eq!(made, [implied.join("docs"), implied.join("empty")]);
        assert_eq!(tree(&implied), ["docs/", "docs/img/", "docs/img/a.png", "docs/img/b.png", "docs/readme.txt", "empty/"]);

        // A folder together with something inside it, and the same item
        // twice: each selected item still lands in `dest` on its own.
        let overlap = dest("overlap");
        let made = extract_items(&archive, &strings(&["docs/img", "docs/img/a.png", "top.txt", "top.txt"]), &overlap, &cancel, &bytes).unwrap();
        assert_eq!(made, [overlap.join("img"), overlap.join("a.png"), overlap.join("top.txt"), overlap.join("top (2).txt")]);
        assert_eq!(tree(&overlap), ["a.png", "img/", "img/a.png", "img/b.png", "top (2).txt", "top.txt"]);
        assert_eq!(fs::read(overlap.join("a.png")).unwrap(), b"png");
        assert_eq!(fs::read_to_string(overlap.join("top (2).txt")).unwrap(), "top");

        // A folder in the way of a file, and a file in the way of a folder.
        let clash = dest("clash");
        fs::create_dir(clash.join("top.txt")).unwrap();
        fs::write(clash.join("img"), "a file").unwrap();
        let made = extract_items(&archive, &strings(&["top.txt", "docs/img"]), &clash, &cancel, &bytes).unwrap();
        assert_eq!(made, [clash.join("top (2).txt"), clash.join("img (2)")]);
        assert_eq!(tree(&clash), ["img", "img (2)/", "img (2)/a.png", "img (2)/b.png", "top (2).txt", "top.txt/"]);
        assert_eq!(fs::read_to_string(clash.join("img")).unwrap(), "a file");

        // Slashes around a path do not matter; nothing selected, nothing done.
        let loose = dest("loose");
        assert_eq!(extract_items(&archive, &strings(&["docs/img/"]), &loose, &cancel, &bytes).unwrap(), [loose.join("img")]);
        assert_eq!(extract_items(&archive, &[], &loose, &cancel, &bytes).unwrap(), Vec::<PathBuf>::new());

        // Something the archive does not hold is an error, and whatever was
        // unpacked alongside it is taken back.
        let failed = dest("failed");
        fs::write(failed.join("keep.txt"), "keep").unwrap();
        let error = extract_items(&archive, &strings(&["top.txt", "docs/img", "nope.txt"]), &failed, &cancel, &bytes).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert!(error.to_string().contains("nope.txt"), "{error}");
        assert_eq!(tree(&failed), ["keep.txt"]);
        // A path that leads out of the archive is refused before anything happens.
        for bad in ["../top.txt", "docs/../../x", "/top.txt", ""] {
            let error = extract_items(&archive, &strings(&["top.txt", bad]), &failed, &cancel, &bytes).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{bad:?}");
        }
        assert_eq!(tree(&failed), ["keep.txt"]);
        // `dest` has to exist already.
        assert!(extract_items(&archive, &strings(&["top.txt"]), &d.join("no such folder"), &cancel, &bytes).is_err());
        assert!(!d.join("no such folder").exists());

        // Cancelled before it starts: nothing is written, and that is no error.
        cancel.store(true, Ordering::Relaxed);
        assert_eq!(extract_items(&archive, &strings(&["top.txt", "docs"]), &failed, &cancel, &bytes).unwrap(), Vec::<PathBuf>::new());
        assert_eq!(tree(&failed), ["keep.txt"]);
        extract(&archive, &d.join("cancelled"), &cancel, &bytes).unwrap();
        assert_eq!(tree(&d.join("cancelled")), NOTHING);
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn extracted_files_keep_their_date() {
        let d = scratch("dates");
        let archive = d.join("dated.7z");
        make_7z(&archive, &[("a.txt", Some(b"alpha"))], &[]);
        let (cancel, bytes) = flags();
        extract(&archive, &d.join("out"), &cancel, &bytes).unwrap();
        let modified = fs::metadata(d.join("out/a.txt")).unwrap().modified().unwrap();
        assert_eq!(modified.duration_since(SystemTime::UNIX_EPOCH).unwrap().as_secs(), STAMP);
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn sevenz_round_trip() {
        let d = scratch("7z");
        let archive = d.join("sample.7z");
        let big = vec![9u8; 70_000];
        make_7z(
            &archive,
            &[("docs/empty/", None), ("docs/a.txt", Some(b"alpha")), ("docs/sub/b.bin", Some(&big)), ("docs/nothing.txt", None), ("top.txt", Some(b"top"))],
            &[("solid/one.txt", b"one"), ("solid/two.txt", b"second"), ("solid/three.txt", b"three")],
        );
        let (cancel, bytes) = flags();

        let items = list(&archive).unwrap();
        assert_well_formed(&items);
        assert_eq!(
            sorted_paths(&items),
            ["docs", "docs/a.txt", "docs/empty", "docs/nothing.txt", "docs/sub", "docs/sub/b.bin", "solid", "solid/one.txt", "solid/three.txt", "solid/two.txt", "top.txt"]
        );
        assert_eq!(item(&items, "docs/a.txt"), &Item { path: "docs/a.txt".into(), is_dir: false, size: 5, modified: STAMP as i64 });
        assert_eq!(item(&items, "docs/sub/b.bin").size, 70_000);
        assert_eq!(item(&items, "docs/nothing.txt").size, 0);
        assert_eq!(item(&items, "solid/two.txt").size, 6);
        assert!(item(&items, "docs/empty").is_dir && item(&items, "docs").is_dir && item(&items, "solid").is_dir);
        assert!(!item(&items, "docs/nothing.txt").is_dir);
        assert_eq!(item(&items, "docs/sub").modified, i64::MIN);

        let out = d.join("out");
        extract(&archive, &out, &cancel, &bytes).unwrap();
        assert_eq!(
            tree(&out),
            ["docs/", "docs/a.txt", "docs/empty/", "docs/nothing.txt", "docs/sub/", "docs/sub/b.bin", "solid/", "solid/one.txt", "solid/three.txt", "solid/two.txt", "top.txt"]
        );
        assert_eq!(fs::read_to_string(out.join("docs/a.txt")).unwrap(), "alpha");
        assert_eq!(fs::read(out.join("docs/sub/b.bin")).unwrap(), big);
        assert_eq!(fs::read(out.join("docs/nothing.txt")).unwrap(), b"");
        assert_eq!(fs::read_to_string(out.join("solid/three.txt")).unwrap(), "three");
        assert_eq!(bytes.load(Ordering::Relaxed), 5 + 70_000 + 3 + 3 + 6 + 5);
        // Unpacking is into a new folder only.
        assert!(extract(&archive, &out, &cancel, &bytes).is_err());

        let dest = d.join("dest");
        fs::create_dir(&dest).unwrap();
        bytes.store(0, Ordering::Relaxed);
        // The middle file of a solid block: the one before it has to be
        // decoded on the way, but must not be written, nor counted.
        let made = extract_items(&archive, &strings(&["solid/two.txt"]), &dest, &cancel, &bytes).unwrap();
        assert_eq!(made, [dest.join("two.txt")]);
        assert_eq!(tree(&dest), ["two.txt"]);
        assert_eq!(fs::read_to_string(dest.join("two.txt")).unwrap(), "second");
        assert_eq!(bytes.load(Ordering::Relaxed), 6);

        let made = extract_items(&archive, &strings(&["docs", "solid/two.txt", "docs/nothing.txt", "docs/empty"]), &dest, &cancel, &bytes).unwrap();
        assert_eq!(made, [dest.join("docs"), dest.join("two (2).txt"), dest.join("nothing.txt"), dest.join("empty")]);
        assert_eq!(
            tree(&dest),
            ["docs/", "docs/a.txt", "docs/empty/", "docs/nothing.txt", "docs/sub/", "docs/sub/b.bin", "empty/", "nothing.txt", "two (2).txt", "two.txt"]
        );
        assert_eq!(fs::read(dest.join("docs/sub/b.bin")).unwrap(), big);
        assert!(extract_items(&archive, &strings(&["solid/four.txt"]), &dest, &cancel, &bytes).is_err());
        fs::remove_dir_all(&d).unwrap();
    }

    /// The tar the tests look into. "docs/a.txt" is in it twice, as happens
    /// when a tar is updated by appending; the later one counts.
    fn sample_tar() -> Vec<u8> {
        use tar::EntryType::{Directory, Regular, Symlink};
        make_tar(&[
            ("docs/a.txt", Regular, b"old"),
            ("docs/sub/b.txt", Regular, b"bravo"),
            ("docs/empty/", Directory, b""),
            ("./top.txt", Regular, b"top"),
            ("docs/a.txt", Regular, b"alpha"),
            ("link", Symlink, b"/somewhere/else"),
            ("docs/shortcut", Symlink, b"../top.txt"),
        ])
    }

    #[test]
    fn tar_and_tar_gz_list_and_extract_items() {
        let d = scratch("tar");
        fs::write(d.join("sample.tar"), sample_tar()).unwrap();
        fs::write(d.join("sample.tar.gz"), gzip(&sample_tar())).unwrap();
        fs::write(d.join("sample.tgz"), gzip(&sample_tar())).unwrap();
        for name in ["sample.tar", "sample.tar.gz", "sample.tgz"] {
            let archive = d.join(name);
            let (cancel, bytes) = flags();
            let items = list(&archive).unwrap();
            assert_well_formed(&items);
            // Links are not listed: they could not be unpacked on their own.
            assert_eq!(sorted_paths(&items), ["docs", "docs/a.txt", "docs/empty", "docs/sub", "docs/sub/b.txt", "top.txt"], "{name}");
            assert_eq!(item(&items, "docs/a.txt"), &Item { path: "docs/a.txt".into(), is_dir: false, size: 5, modified: STAMP as i64 });
            assert_eq!(item(&items, "docs/empty"), &Item { path: "docs/empty".into(), is_dir: true, size: 0, modified: STAMP as i64 });
            assert_eq!(item(&items, "docs"), &Item { path: "docs".into(), is_dir: true, size: 0, modified: i64::MIN });
            assert_eq!(item(&items, "top.txt").size, 3);

            let dest = d.join(format!("{name} dest"));
            fs::create_dir(&dest).unwrap();
            let made = extract_items(&archive, &strings(&["docs/sub/b.txt", "docs", "top.txt"]), &dest, &cancel, &bytes).unwrap();
            assert_eq!(made, [dest.join("b.txt"), dest.join("docs"), dest.join("top.txt")], "{name}");
            assert_eq!(tree(&dest), ["b.txt", "docs/", "docs/a.txt", "docs/empty/", "docs/sub/", "docs/sub/b.txt", "top.txt"], "{name}");
            assert_eq!(fs::read_to_string(dest.join("docs/a.txt")).unwrap(), "alpha");
            assert_eq!(fs::read_to_string(dest.join("b.txt")).unwrap(), "bravo");
            assert_eq!(fs::read_to_string(dest.join("docs/sub/b.txt")).unwrap(), "bravo");
            // "old" is written first and then replaced by "alpha".
            assert_eq!(bytes.load(Ordering::Relaxed), 3 + 5 + 3 + 5);
            let modified = fs::metadata(dest.join("top.txt")).unwrap().modified().unwrap();
            assert_eq!(modified.duration_since(SystemTime::UNIX_EPOCH).unwrap().as_secs(), STAMP);

            let made = extract_items(&archive, &strings(&["docs/a.txt", "top.txt"]), &dest, &cancel, &bytes).unwrap();
            assert_eq!(made, [dest.join("a.txt"), dest.join("top (2).txt")], "{name}");
            assert_eq!(fs::read_to_string(dest.join("a.txt")).unwrap(), "alpha");
            assert!(extract_items(&archive, &strings(&["link"]), &dest, &cancel, &bytes).is_err());
            assert!(!dest.join("link").exists());
        }
        fs::remove_dir_all(&d).unwrap();
    }

    /// Entry names that try to get out of the folder an archive is unpacked
    /// into. `absolute` is a full path into the test's own folder, so that
    /// even a failing test would do no harm.
    fn escaping_names(absolute: &str) -> Vec<String> {
        strings(&["../evil.txt", "sub/../../evil2.txt", "..\\evil3.txt", "sub\\..\\..\\evil4.txt", "sub/deep/../../../evil5.txt", absolute])
    }

    /// The whole check for one archive that holds "ok.txt", "sub/fine.txt"
    /// and the names above: they are not listed, and neither way of
    /// unpacking creates anything but the two good files.
    fn assert_nothing_escapes(d: &Path, archive_name: &str) {
        let (cancel, bytes) = flags();
        let archive = d.join("box").join(archive_name);

        let items = list(&archive).unwrap();
        assert_well_formed(&items);
        assert_eq!(sorted_paths(&items), ["ok.txt", "sub", "sub/fine.txt"]);

        extract(&archive, &d.join("box/out"), &cancel, &bytes).unwrap();
        fs::create_dir(d.join("box/dest")).unwrap();
        let made = extract_items(&archive, &strings(&["sub", "ok.txt"]), &d.join("box/dest"), &cancel, &bytes).unwrap();
        assert_eq!(made, [d.join("box/dest/sub"), d.join("box/dest/ok.txt")]);
        for bad in ["../evil.txt", "sub/../../evil2.txt", "..", "sub/.."] {
            assert!(extract_items(&archive, &strings(&[bad]), &d.join("box/dest"), &cancel, &bytes).is_err(), "{bad}");
        }

        // The complete content of the test folder: the archive, the two
        // unpacked copies, and not one file more.
        let archive_name = format!("box/{archive_name}");
        let mut expected = vec!["box/", archive_name.as_str()];
        expected.extend(["box/dest/", "box/dest/ok.txt", "box/dest/sub/", "box/dest/sub/fine.txt"]);
        expected.extend(["box/out/", "box/out/ok.txt", "box/out/sub/", "box/out/sub/fine.txt"]);
        expected.sort();
        assert_eq!(tree(d), expected);
        assert_eq!(fs::read_to_string(d.join("box/out/sub/fine.txt")).unwrap(), "fine");
        assert_eq!(fs::read_to_string(d.join("box/dest/ok.txt")).unwrap(), "ok");
        assert_eq!(bytes.load(Ordering::Relaxed), 2 * (2 + 4));
    }

    #[test]
    fn zip_entries_cannot_escape() {
        let d = scratch("escape-zip");
        fs::create_dir(d.join("box")).unwrap();
        let absolute = d.join("abs.txt").to_string_lossy().into_owned();
        let mut entries: Vec<(String, &[u8])> = vec![("ok.txt".to_string(), b"ok")];
        entries.extend(escaping_names(&absolute).into_iter().map(|name| (name, &b"evil"[..])));
        entries.push(("sub/fine.txt".to_string(), b"fine"));
        let entries: Vec<(&str, &[u8])> = entries.iter().map(|(name, data)| (name.as_str(), *data)).collect();
        make_zip(&d.join("box/evil.zip"), &entries);
        assert_nothing_escapes(&d, "evil.zip");
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn tar_entries_cannot_escape() {
        for name in ["evil.tar", "evil.tar.gz"] {
            let d = scratch("escape-tar");
            fs::create_dir(d.join("box")).unwrap();
            let absolute = d.join("abs.txt").to_string_lossy().into_owned();
            // A tar header has room for 100 bytes of name.
            let names: Vec<String> = escaping_names(&absolute).into_iter().filter(|name| name.len() <= 100).collect();
            let mut entries: Vec<(&str, tar::EntryType, &[u8])> = vec![("ok.txt", tar::EntryType::Regular, b"ok")];
            entries.extend(names.iter().map(|name| (name.as_str(), tar::EntryType::Regular, &b"evil"[..])));
            // A folder entry must not get out either.
            entries.push(("../evil-folder/", tar::EntryType::Directory, b""));
            entries.push(("sub/fine.txt", tar::EntryType::Regular, b"fine"));
            let bytes = make_tar(&entries);
            fs::write(d.join("box").join(name), if name.ends_with(".gz") { gzip(&bytes) } else { bytes }).unwrap();
            assert_nothing_escapes(&d, name);
            fs::remove_dir_all(&d).unwrap();
        }
    }

    #[test]
    fn sevenz_entries_cannot_escape() {
        let d = scratch("escape-7z");
        fs::create_dir(d.join("box")).unwrap();
        let absolute = d.join("abs.txt").to_string_lossy().into_owned();
        let names = escaping_names(&absolute);
        let mut files: Vec<(&str, Option<&[u8]>)> = vec![("ok.txt", Some(b"ok")), ("../evil-folder/", None), ("../evil-empty.txt", None)];
        files.extend(names.iter().map(|name| (name.as_str(), Some(&b"evil"[..]))));
        // In a solid block too, where the unwanted file's data has to be read.
        make_7z(&d.join("box/evil.7z"), &files, &[("../evil-solid.txt", b"evil"), ("sub/fine.txt", b"fine")]);
        assert_nothing_escapes(&d, "evil.7z");
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn rar_tool_listings_are_understood() {
        // Printed by an Italian UnRAR 7.12: the headings are translated, the
        // rows are not. The last two rows are how an archive made on Unix looks.
        let unrar = concat!(
            "\r\nUNRAR 7.12 x64 gratuito      Copyright (c) 1993-2025 Alexander Roshal\r\n\r\n",
            "Archivio: t.rar\r\nDettagli: RAR 5\r\n\r\n",
            " Attributi       Dimens.  Data    Orario Nome\r\n",
            "----------- ---------  ---------- -----  ----\r\n",
            "    ..A....         6  2026-12-02 23:55  in\\a.txt\r\n",
            "*   ..A....     70000  2026-12-02 23:55  in\\sub dir\\b  c.txt\r\n",
            "    ...D...         0  2026-12-02 23:55  in\\sub dir\r\n",
            " -rw-r--r--      1234  2024-05-17 09:30  unix/file.txt\r\n",
            " drwxr-xr-x         0  2024-05-17 09:30  unix\r\n",
            "----------- ---------  ---------- -----  ----\r\n",
            "                71240                    5\r\n\r\n",
        );
        let items = parse_unrar_list(unrar);
        let brief: Vec<(&str, bool, u64)> = items.iter().map(|i| (i.path.as_str(), i.is_dir, i.size)).collect();
        assert_eq!(brief, [("in\\a.txt", false, 6), ("in\\sub dir\\b  c.txt", false, 70_000), ("in\\sub dir", true, 0), ("unix/file.txt", false, 1234), ("unix", true, 0)]);
        assert_eq!(items[0].modified, parse_local("2026-12-02", "23:55"));
        assert_ne!(items[0].modified, NO_DATE);
        assert_eq!(sorted_paths(&tidy(items)), ["in", "in/a.txt", "in/sub dir", "in/sub dir/b  c.txt", "unix", "unix/file.txt"]);
        assert_eq!(parse_unrar_list("t.rar is not RAR archive\n"), []);

        let seven = concat!(
            "Path = docs\nFolder = +\nSize = 0\nPacked Size = 0\nModified = 2024-05-17 09:30:15\nAttributes = D\n\n",
            "Path = docs\\a b.txt\nFolder = -\nSize = 1234\nPacked Size = 600\nModified = 2024-05-17 09:30:15.1234567\nAttributes = A\nCRC = 9F606EEC\n\n",
            "Path = unix/dir\nSize = 0\nAttributes = D drwxr-xr-x\n",
        );
        let items = parse_7z_list(seven);
        assert_eq!(items[0], Item { path: "docs".into(), is_dir: true, size: 0, modified: parse_local("2024-05-17", "09:30:15") });
        assert_eq!(items[1], Item { path: "docs\\a b.txt".into(), is_dir: false, size: 1234, modified: parse_local("2024-05-17", "09:30:15") });
        assert_eq!(items[2], Item { path: "unix/dir".into(), is_dir: true, size: 0, modified: NO_DATE });
        assert_eq!(items.len(), 3);

        let names = "docs/\ndocs/a b.txt\ndocs/link\n";
        let detailed = concat!(
            "drwxr-xr-x  0 0      0           0 May 17 09:30 docs/\n",
            "-rw-r--r--  0 0      0        1234 May 17 09:30 docs/a b.txt\n",
            "lrwxrwxrwx  0 0      0           0 May 17 09:30 docs/link -> a b.txt\n",
        );
        let items = parse_bsdtar_list(names, detailed);
        let brief: Vec<(&str, bool, u64)> = items.iter().map(|i| (i.path.as_str(), i.is_dir, i.size)).collect();
        assert_eq!(brief, [("docs/", true, 0), ("docs/a b.txt", false, 1234), ("docs/link", false, 0)]);
        // Without usable details there are still the names.
        assert_eq!(parse_bsdtar_list(names, "").len(), 3);

        let items = parse_lsar_list("t.rar: RAR 5\ndocs/\ndocs/a b.txt\n");
        let brief: Vec<(&str, bool, u64, i64)> = items.iter().map(|i| (i.path.as_str(), i.is_dir, i.size, i.modified)).collect();
        assert_eq!(brief, [("docs/", true, 0, NO_DATE), ("docs/a b.txt", false, 0, NO_DATE)]);
    }

    /// The program that can make a rar, where WinRAR / rar is installed.
    /// It is not free software, so most machines do not have it.
    fn rar_packer() -> Option<PathBuf> {
        let name = if cfg!(windows) { "Rar.exe" } else { "rar" };
        let beside_tool = rar_tool().map(|tool| tool.program.with_file_name(name));
        let path = std::env::var_os("PATH").unwrap_or_default();
        let on_path: Vec<PathBuf> = std::env::split_paths(&path).map(|folder| folder.join(name)).collect();
        beside_tool.into_iter().chain(on_path).find(|program| program.is_absolute() && program.is_file())
    }

    #[test]
    fn rar_goes_through_an_installed_tool() {
        // A space in the path on purpose: it has to survive the trip to the tool.
        let d = scratch("rar tool");
        let (cancel, bytes) = flags();
        assert_eq!(rar_tool_available(), rar_tool().is_some());

        // A file that is no rar at all, and one that does not exist: always
        // an error, never a panic, and nothing is left behind.
        let garbage = d.join("garbage.rar");
        fs::write(&garbage, b"this is not a rar archive").unwrap();
        let error = list(&garbage).unwrap_err();
        if !rar_tool_available() {
            let wanted = if cfg!(windows) { "needs WinRAR or 7-Zip to be installed" } else { "needs unrar or 7z to be installed" };
            assert!(error.to_string().contains(wanted), "{error}");
        }
        assert!(extract(&garbage, &d.join("out"), &cancel, &bytes).is_err());
        assert!(extract_items(&garbage, &strings(&["a.txt"]), &d, &cancel, &bytes).is_err());
        assert!(list(&d.join("missing.rar")).is_err());
        assert!(extract(&d.join("missing.rar"), &d.join("out"), &cancel, &bytes).is_err());
        assert_eq!(tree(&d), ["garbage.rar"]);
        assert_eq!(bytes.load(Ordering::Relaxed), 0);

        // The rest needs a real archive, which only the rar packer can make.
        let (true, Some(packer)) = (rar_tool_available(), rar_packer()) else {
            eprintln!("no rar packer on this machine: unpacking a real .rar is not tested");
            fs::remove_dir_all(&d).unwrap();
            return;
        };
        fs::create_dir_all(d.join("in/docs/sub dir/deep")).unwrap();
        fs::create_dir_all(d.join("in/docs/empty")).unwrap();
        fs::write(d.join("in/docs/a.txt"), "alpha").unwrap();
        fs::write(d.join("in/docs/sub dir/b c.txt"), "bravo").unwrap();
        fs::write(d.join("in/docs/sub dir/deep/\u{e8} \u{fc}.txt"), "accents").unwrap();
        fs::write(d.join("in/docs/big.bin"), vec![3u8; 70_000]).unwrap();
        fs::write(d.join("in/top.txt"), "top").unwrap();
        let archive = d.join("sample.rar");
        let mut pack = Command::new(packer);
        pack.current_dir(d.join("in")).args(["a", "-r", "-idq"]).arg(&archive).args(["docs", "top.txt"]).stdin(Stdio::null());
        let packed = pack.output();
        if !packed.is_ok_and(|output| output.status.success()) || !archive.is_file() {
            eprintln!("the rar packer did not make an archive: unpacking a real .rar is not tested");
            fs::remove_dir_all(&d).unwrap();
            return;
        }
        fs::remove_dir_all(d.join("in")).unwrap();
        fs::remove_file(&garbage).unwrap();
        let everything = [
            "docs/",
            "docs/a.txt",
            "docs/big.bin",
            "docs/empty/",
            "docs/sub dir/",
            "docs/sub dir/b c.txt",
            "docs/sub dir/deep/",
            "docs/sub dir/deep/\u{e8} \u{fc}.txt",
            "top.txt",
        ];

        let items = list(&archive).unwrap();
        assert_well_formed(&items);
        let mut listed: Vec<String> = items.iter().map(|i| if i.is_dir { format!("{}/", i.path) } else { i.path.clone() }).collect();
        listed.sort();
        assert_eq!(listed, everything);
        for (path, size) in [("docs/a.txt", 5), ("docs/big.bin", 70_000), ("docs/sub dir/b c.txt", 5), ("top.txt", 3)] {
            let file = item(&items, path);
            assert!(file.size == size && file.modified != NO_DATE, "{file:?}");
        }

        let out = d.join("out");
        extract(&archive, &out, &cancel, &bytes).unwrap();
        assert_eq!(tree(&out), everything);
        assert_eq!(fs::read_to_string(out.join("docs/sub dir/deep/\u{e8} \u{fc}.txt")).unwrap(), "accents");
        assert_eq!(bytes.load(Ordering::Relaxed), 5 + 70_000 + 5 + 7 + 3);
        assert!(extract(&archive, &out, &cancel, &bytes).is_err());

        let dest = d.join("dest");
        fs::create_dir(&dest).unwrap();
        bytes.store(0, Ordering::Relaxed);
        let made = extract_items(&archive, &strings(&["docs/sub dir", "docs/a.txt", "top.txt"]), &dest, &cancel, &bytes).unwrap();
        assert_eq!(made, [dest.join("sub dir"), dest.join("a.txt"), dest.join("top.txt")]);
        assert_eq!(tree(&dest), ["a.txt", "sub dir/", "sub dir/b c.txt", "sub dir/deep/", "sub dir/deep/\u{e8} \u{fc}.txt", "top.txt"]);
        assert_eq!(fs::read_to_string(dest.join("sub dir/b c.txt")).unwrap(), "bravo");
        assert_eq!(bytes.load(Ordering::Relaxed), 5 + 7 + 5 + 3);

        // No overwriting, overlapping selections, an empty folder.
        fs::write(dest.join("a.txt"), "mine").unwrap();
        let made = extract_items(&archive, &strings(&["docs/a.txt", "docs/sub dir", "docs/sub dir/b c.txt", "docs/empty"]), &dest, &cancel, &bytes).unwrap();
        assert_eq!(made, [dest.join("a (2).txt"), dest.join("sub dir (2)"), dest.join("b c.txt"), dest.join("empty")]);
        assert_eq!(fs::read_to_string(dest.join("a.txt")).unwrap(), "mine");
        assert_eq!(fs::read_to_string(dest.join("a (2).txt")).unwrap(), "alpha");
        assert_eq!(fs::read_to_string(dest.join("b c.txt")).unwrap(), "bravo");
        assert_eq!(fs::read_to_string(dest.join("sub dir (2)/b c.txt")).unwrap(), "bravo");
        assert!(dest.join("empty").is_dir());

        // Asking for something that is not there fails before unpacking and leaves no trace.
        let before = tree(&dest);
        assert!(extract_items(&archive, &strings(&["top.txt", "docs/nope.txt"]), &dest, &cancel, &bytes).is_err());
        assert_eq!(tree(&dest), before);

        // The private temp folders are gone again.
        let ours = format!("blitz-rar-{}-", std::process::id());
        let in_temp = fs::read_dir(std::env::temp_dir()).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned());
        let left: Vec<String> = in_temp.filter(|name| name.starts_with(&ours)).collect();
        assert_eq!(left, NOTHING);
        fs::remove_dir_all(&d).unwrap();
    }
}
