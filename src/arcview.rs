//! Browsing inside archives as if they were folders.
//!
//! A path such as `C:\stuff\pack.zip\docs` does not exist on disk: `pack.zip`
//! is a file. [`locate`] splits such a path into the archive file and the
//! folder inside it, and [`entries`] produces the listing for that folder
//! from the archive's table of contents. Items can be opened, copied out and
//! extracted; in a zip they can also be added, renamed and removed (see
//! `archive::change`). Every other kind of archive is read-only here.

use std::collections::HashMap;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use crate::archive::{self, Item};
use crate::fsx::{Entry, F_DIR, F_HIDDEN, F_SIZED, NO_TIME};

/// Whether a file with this name can be opened like a folder. A .rar only
/// when a program that can read it is installed; without one it is left to
/// whatever the system opens it with.
pub fn can_browse(name: &str) -> bool {
    match archive::format_of(name) {
        Some(archive::Format::Rar) => archive::rar_tool_available(),
        Some(_) => true,
        None => false,
    }
}

/// Splits a path that leads into an archive: the archive file, and the
/// folder inside it ('/'-separated, empty for the archive's top level).
/// `None` for every ordinary path.
///
/// Only touches the disk when a part of the path is *named* like an archive,
/// so ordinary folders cost a few string comparisons and nothing else.
pub fn locate(path: &Path) -> Option<(PathBuf, String)> {
    let parts: Vec<Component> = path.components().collect();
    let mut file = PathBuf::new();
    for (i, part) in parts.iter().enumerate() {
        file.push(part);
        let Component::Normal(name) = part else { continue };
        if can_browse(&name.to_string_lossy()) && file.is_file() {
            let inner: Vec<String> = parts[i + 1..].iter().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
            return Some((file, inner.join("/")));
        }
    }
    None
}

/// The path inside the archive of `name` in the folder `inner`.
pub fn join(inner: &str, name: &str) -> String {
    if inner.is_empty() { name.to_string() } else { format!("{inner}/{name}") }
}

type Stamp = (u64, Option<SystemTime>);
type Cached = (PathBuf, Stamp, Arc<Vec<Item>>);

/// The tables of contents read last, so moving around inside an archive
/// (and coming back to it) does not read it again. Checked against the
/// file's size and date, so a changed archive is read afresh.
static LISTINGS: Mutex<Vec<Cached>> = Mutex::new(Vec::new());

fn listing(file: &Path) -> io::Result<Arc<Vec<Item>>> {
    let md = std::fs::metadata(file)?;
    let stamp: Stamp = (md.len(), md.modified().ok());
    if let Some((_, _, items)) = LISTINGS.lock().unwrap().iter().find(|(f, s, _)| f == file && *s == stamp) {
        return Ok(items.clone());
    }
    let items = Arc::new(archive::list(file)?);
    let mut cache = LISTINGS.lock().unwrap();
    cache.retain(|(f, _, _)| f != file);
    cache.push((file.to_path_buf(), stamp, items.clone()));
    if cache.len() > 6 {
        cache.remove(0);
    }
    Ok(items)
}

/// Forgets the table of contents kept for `file`, which is about to change.
pub fn forget(file: &Path) {
    LISTINGS.lock().unwrap_or_else(|e| e.into_inner()).retain(|(f, _, _)| f != file);
}

/// The listing of one folder inside an archive. Folders come with the total
/// size of what they hold, which the table of contents gives for free.
pub fn entries(file: &Path, inner: &str) -> io::Result<Vec<Entry>> {
    let items = listing(file)?;
    children(&items, inner).ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such folder in this archive"))
}

fn children(items: &[Item], inner: &str) -> Option<Vec<Entry>> {
    if !inner.is_empty() && !items.iter().any(|it| it.is_dir && it.path == inner) {
        return None;
    }
    let prefix = if inner.is_empty() { String::new() } else { format!("{inner}/") };
    let mut files: Vec<Entry> = Vec::new();
    // Folder name -> (bytes below it, its own date).
    let mut folders: HashMap<&str, (u64, i64)> = HashMap::new();
    for item in items {
        let Some(rest) = item.path.strip_prefix(prefix.as_str()) else { continue };
        if rest.is_empty() {
            continue;
        }
        let modified = if item.modified == i64::MIN { NO_TIME } else { item.modified };
        match rest.split_once('/') {
            // Something deeper: it only adds to the size of the folder it is in.
            Some((folder, _)) => folders.entry(folder).or_insert((0, NO_TIME)).0 += item.size,
            None if item.is_dir => folders.entry(rest).or_insert((0, NO_TIME)).1 = modified,
            None => files.push(Entry::new(rest.to_string(), item.size, modified, hidden_flag(rest))),
        }
    }
    let mut out: Vec<Entry> =
        folders.into_iter().map(|(name, (size, modified))| Entry::new(name.to_string(), size, modified, F_DIR | F_SIZED | hidden_flag(name))).collect();
    out.append(&mut files);
    Some(out)
}

fn hidden_flag(name: &str) -> u8 {
    if cfg!(unix) && name.starts_with('.') { F_HIDDEN } else { 0 }
}

// ---------------------------------------------------------------------------
// Opening a file straight from an archive
// ---------------------------------------------------------------------------

fn temp_base() -> PathBuf {
    std::env::temp_dir().join("blitz-open")
}

/// A new folder for one file that is opened from where no program could
/// read it (inside an archive, on a server). Not created yet.
pub fn temp_folder() -> PathBuf {
    static SEQ: AtomicU32 = AtomicU32::new(0);
    temp_base().join(format!("{}-{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed)))
}

/// Unpacks one file to a temporary folder and opens it with its default
/// application. Runs on its own thread; problems are reported through `notes`.
pub fn open_item(file: PathBuf, inner: String, notes: Sender<String>) {
    let folder = temp_folder();
    std::thread::spawn(move || {
        let result = std::fs::create_dir_all(&folder).and_then(|()| archive::extract_items(&file, &[inner], &folder, &AtomicBool::new(false), &AtomicU64::new(0)));
        let outcome = match result {
            Ok(made) => match made.first() {
                Some(path) => crate::platform::open_path(path),
                None => Err("That file is not in the archive any more.".to_string()),
            },
            Err(e) => Err(format!("Could not open it from the archive: {e}")),
        };
        if let Err(why) = outcome {
            let _ = notes.send(why);
        }
    });
}

/// Removes files opened from archives on earlier days. They cannot be removed
/// right after opening: the application showing them may still need them.
pub fn sweep_temp() {
    std::thread::spawn(|| {
        let Ok(folders) = std::fs::read_dir(temp_base()) else { return };
        for folder in folders.flatten() {
            let old = folder.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age > Duration::from_secs(24 * 3600));
            if old {
                let _ = std::fs::remove_dir_all(folder.path());
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(path: &str, is_dir: bool, size: u64) -> Item {
        Item { path: path.to_string(), is_dir, size, modified: 1_700_000_000 }
    }

    fn sample() -> Vec<Item> {
        vec![
            item("docs", true, 0),
            item("docs/a.txt", false, 10),
            item("docs/img", true, 0),
            item("docs/img/p.png", false, 300),
            item("readme.md", false, 5),
        ]
    }

    #[test]
    fn top_level_lists_folders_with_their_sizes() {
        let mut got = children(&sample(), "").unwrap();
        got.sort_by(|a, b| a.name.cmp(&b.name));
        assert_eq!(got.len(), 2);
        assert_eq!(&*got[0].name, "docs");
        assert!(got[0].is_dir());
        assert_eq!(got[0].size, 310);
        assert_ne!(got[0].flags & F_SIZED, 0);
        assert_eq!(&*got[1].name, "readme.md");
        assert_eq!(got[1].size, 5);
    }

    #[test]
    fn a_folder_inside_lists_only_its_own_children() {
        let mut got = children(&sample(), "docs").unwrap();
        got.sort_by(|a, b| a.name.cmp(&b.name));
        let names: Vec<&str> = got.iter().map(|e| &*e.name).collect();
        assert_eq!(names, ["a.txt", "img"]);
        assert_eq!(got[1].size, 300);
        assert!(children(&sample(), "docs/img").unwrap().iter().all(|e| !e.is_dir()));
    }

    #[test]
    fn a_folder_that_is_not_there_is_an_error_not_an_empty_listing() {
        assert!(children(&sample(), "nope").is_none());
        // A name that merely starts the same must not match.
        assert!(children(&sample(), "doc").is_none());
    }

    #[test]
    fn locate_leaves_ordinary_paths_alone() {
        assert_eq!(locate(Path::new(if cfg!(windows) { r"C:\Windows\System32" } else { "/usr/lib" })), None);
        // Named like an archive but not an existing file: still an ordinary path.
        assert_eq!(locate(&std::env::temp_dir().join("blitz-no-such-archive.zip").join("inner")), None);
    }

    #[test]
    fn locate_splits_at_the_archive_file() {
        let file = std::env::temp_dir().join(format!("blitz-arcview-test-{}.zip", std::process::id()));
        std::fs::write(&file, b"not really a zip").unwrap();
        assert_eq!(locate(&file), Some((file.clone(), String::new())));
        assert_eq!(locate(&file.join("docs").join("img")), Some((file.clone(), "docs/img".to_string())));
        std::fs::remove_file(&file).unwrap();
    }
}
