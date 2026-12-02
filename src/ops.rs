//! File operations (copy, move, delete, recycle) run on a worker thread with
//! live progress and cancellation. Nothing here ever overwrites an existing
//! file: on a name clash the new item gets a unique name instead.

use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, channel};

use eframe::egui::Context;

pub enum OpKind {
    Copy { sources: Vec<PathBuf>, dest: PathBuf },
    Move { sources: Vec<PathBuf>, dest: PathBuf },
    /// Send to the recycle bin / trash.
    Trash { paths: Vec<PathBuf> },
    /// Delete permanently.
    Delete { paths: Vec<PathBuf> },
    /// Move each item to an exact path (how undo puts things back).
    MoveExact { pairs: Vec<(PathBuf, PathBuf)> },
    /// Bring items back out of the recycle bin to where they were.
    Restore { paths: Vec<PathBuf> },
}

impl OpKind {
    pub fn title(&self) -> &'static str {
        match self {
            OpKind::Copy { .. } => "Copying",
            OpKind::Move { .. } | OpKind::MoveExact { .. } => "Moving",
            OpKind::Trash { .. } => "Recycling",
            OpKind::Delete { .. } => "Deleting",
            OpKind::Restore { .. } => "Restoring",
        }
    }
}

/// What a finished operation means for the undo history.
#[derive(Default)]
pub enum Note {
    /// Not undoable (permanent delete), or nothing to record.
    #[default]
    Plain,
    Copy,
    Move,
    Trash(Vec<PathBuf>),
    /// This operation *is* an undo; the text says of what.
    Undo(String),
}

#[derive(Default)]
pub struct Progress {
    pub done_bytes: AtomicU64,
    pub total_bytes: AtomicU64,
    pub done_items: AtomicU64,
    pub cancel: AtomicBool,
}

pub struct Finished {
    pub errors: Vec<String>,
    /// Names created in the destination folder, so the UI can select them.
    pub created: Vec<String>,
    /// Every item that was copied or moved: where it came from, where it is now.
    pub transfers: Vec<(PathBuf, PathBuf)>,
    pub cancelled: bool,
}

pub struct Running {
    pub title: &'static str,
    pub progress: Arc<Progress>,
    pub rx: Receiver<Finished>,
    /// Folder whose listing the operation changes.
    pub affects: Option<PathBuf>,
    pub note: Note,
}

pub fn start(kind: OpKind, ctx: Context) -> Running {
    let progress = Arc::new(Progress::default());
    let (tx, rx) = channel();
    let title = kind.title();
    let affects = match &kind {
        OpKind::Copy { dest, .. } | OpKind::Move { dest, .. } => Some(dest.clone()),
        OpKind::Trash { paths } | OpKind::Delete { paths } | OpKind::Restore { paths } => {
            paths.first().and_then(|p| p.parent()).map(Path::to_path_buf)
        }
        OpKind::MoveExact { pairs } => pairs.first().and_then(|(_, to)| to.parent()).map(Path::to_path_buf),
    };
    let note = match &kind {
        OpKind::Copy { .. } => Note::Copy,
        OpKind::Move { .. } => Note::Move,
        OpKind::Trash { paths } => Note::Trash(paths.clone()),
        _ => Note::Plain,
    };
    let p = progress.clone();
    std::thread::Builder::new()
        .name("fileop".into())
        .spawn(move || {
            let mut w = Worker {
                p,
                ctx: ctx.clone(),
                errors: Vec::new(),
                created: Vec::new(),
                transfers: Vec::new(),
                buf: Vec::new(),
            };
            w.run(kind);
            let cancelled = w.cancelled();
            let _ = tx.send(Finished { errors: w.errors, created: w.created, transfers: w.transfers, cancelled });
            ctx.request_repaint();
        })
        .expect("spawn file operation thread");
    Running { title, progress, rx, affects, note }
}

struct Worker {
    p: Arc<Progress>,
    ctx: Context,
    errors: Vec<String>,
    created: Vec<String>,
    transfers: Vec<(PathBuf, PathBuf)>,
    buf: Vec<u8>,
}

impl Worker {
    fn cancelled(&self) -> bool {
        self.p.cancel.load(Ordering::Relaxed)
    }

    fn fail(&mut self, path: &Path, e: impl std::fmt::Display) {
        if self.errors.len() < 50 {
            self.errors.push(format!("{}: {e}", path.display()));
        }
    }

    fn run(&mut self, kind: OpKind) {
        match kind {
            OpKind::Copy { sources, dest } => {
                self.p.total_bytes.store(total_size(&sources, &self.p.cancel), Ordering::Relaxed);
                for src in sources {
                    if self.cancelled() {
                        break;
                    }
                    self.transfer(&src, &dest, false);
                }
            }
            OpKind::Move { sources, dest } => {
                for src in sources {
                    if self.cancelled() {
                        break;
                    }
                    self.transfer(&src, &dest, true);
                }
            }
            OpKind::Trash { paths } => {
                if let Err(e) = trash::delete_all(&paths) {
                    self.errors.push(format!("Could not move to the recycle bin: {e}"));
                }
            }
            OpKind::Delete { paths } => {
                for p in paths {
                    if self.cancelled() {
                        break;
                    }
                    let res = match fs::symlink_metadata(&p) {
                        Ok(md) if md.is_dir() => fs::remove_dir_all(&p),
                        Ok(_) => fs::remove_file(&p),
                        Err(e) => Err(e),
                    };
                    if let Err(e) = res {
                        self.fail(&p, e);
                    }
                    self.p.done_items.fetch_add(1, Ordering::Relaxed);
                    self.ctx.request_repaint();
                }
            }
            OpKind::MoveExact { pairs } => {
                for (from, to) in pairs {
                    if self.cancelled() {
                        break;
                    }
                    if exists(&to) {
                        self.fail(&to, "something with this name is already there");
                        continue;
                    }
                    match self.move_path(&from, &to) {
                        Ok(()) => {
                            if let Some(n) = to.file_name() {
                                self.created.push(n.to_string_lossy().into_owned());
                            }
                        }
                        Err(e) => self.fail(&from, e),
                    }
                    self.p.done_items.fetch_add(1, Ordering::Relaxed);
                    self.ctx.request_repaint();
                }
            }
            OpKind::Restore { paths } => match restore_from_trash(&paths) {
                Ok(restored) => {
                    self.p.done_items.store(restored.len() as u64, Ordering::Relaxed);
                    self.created.extend(restored);
                }
                Err(e) => self.errors.push(e),
            },
        }
    }

    /// Moves `src` to exactly `target`: an instant rename when both are on
    /// one volume, otherwise copy and then remove the original.
    fn move_path(&mut self, src: &Path, target: &Path) -> io::Result<()> {
        if fs::rename(src, target).is_ok() {
            return Ok(());
        }
        self.p.total_bytes.fetch_add(total_size(&[src.to_path_buf()], &self.p.cancel), Ordering::Relaxed);
        self.copy_tree(src, target)?;
        if self.cancelled() {
            return Ok(());
        }
        if fs::symlink_metadata(src)?.is_dir() { fs::remove_dir_all(src) } else { fs::remove_file(src) }
    }

    /// Copies or moves one top-level item into `dest_dir`.
    fn transfer(&mut self, src: &Path, dest_dir: &Path, is_move: bool) {
        let Some(name) = src.file_name() else { return };
        if dest_dir.starts_with(src) {
            self.fail(src, "the destination is inside the source folder");
            return;
        }
        let same_dir = src.parent() == Some(dest_dir);
        if is_move && same_dir {
            return; // moving something onto itself is a no-op
        }
        let target = unique_name(dest_dir, &name.to_string_lossy(), same_dir);
        let result = if is_move { self.move_path(src, &target) } else { self.copy_tree(src, &target) };
        match result {
            Ok(()) => {
                if let Some(n) = target.file_name() {
                    self.created.push(n.to_string_lossy().into_owned());
                }
                self.transfers.push((src.to_path_buf(), target));
            }
            Err(e) => self.fail(src, e),
        }
        self.p.done_items.fetch_add(1, Ordering::Relaxed);
        self.ctx.request_repaint();
    }

    fn copy_tree(&mut self, src: &Path, dst: &Path) -> io::Result<()> {
        let md = fs::symlink_metadata(src)?;
        if md.file_type().is_symlink() {
            return copy_symlink(src, dst);
        }
        if !md.is_dir() {
            return self.copy_file(src, dst, md.len());
        }
        fs::create_dir(dst)?;
        for entry in fs::read_dir(src)? {
            if self.cancelled() {
                return Ok(());
            }
            let entry = entry?;
            let (from, to) = (entry.path(), dst.join(entry.file_name()));
            if let Err(e) = self.copy_tree(&from, &to) {
                self.fail(&from, e);
            }
        }
        Ok(())
    }

    fn copy_file(&mut self, src: &Path, dst: &Path, len: u64) -> io::Result<()> {
        const BIG: u64 = 64 * 1024 * 1024;
        if len < BIG {
            // The OS fast path (CopyFileEx / copy_file_range), which also
            // carries over timestamps and permissions.
            let n = fs::copy(src, dst)?;
            self.p.done_bytes.fetch_add(n, Ordering::Relaxed);
            return Ok(());
        }
        // Large files go through a chunked loop so the progress bar moves and
        // Cancel takes effect mid-file.
        if self.buf.is_empty() {
            self.buf = vec![0u8; 4 * 1024 * 1024];
        }
        let mut input = fs::File::open(src)?;
        let mut output = fs::OpenOptions::new().write(true).create_new(true).open(dst)?;
        loop {
            if self.cancelled() {
                drop(output);
                let _ = fs::remove_file(dst);
                return Ok(());
            }
            let n = input.read(&mut self.buf)?;
            if n == 0 {
                break;
            }
            output.write_all(&self.buf[..n])?;
            self.p.done_bytes.fetch_add(n as u64, Ordering::Relaxed);
            self.ctx.request_repaint();
        }
        if let Ok(md) = input.metadata() {
            let _ = output.set_permissions(md.permissions());
            if let Ok(t) = md.modified() {
                let _ = output.set_modified(t);
            }
        }
        Ok(())
    }
}

#[cfg(unix)]
fn copy_symlink(src: &Path, dst: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(fs::read_link(src)?, dst)
}

#[cfg(windows)]
fn copy_symlink(src: &Path, dst: &Path) -> io::Result<()> {
    use std::os::windows::fs::{symlink_dir, symlink_file};
    let target = fs::read_link(src)?;
    if fs::metadata(src).map(|m| m.is_dir()).unwrap_or(false) { symlink_dir(target, dst) } else { symlink_file(target, dst) }
}

/// Restores the most recently recycled item for each of `paths`. Returns the
/// names that came back.
fn restore_from_trash(paths: &[PathBuf]) -> Result<Vec<String>, String> {
    let same = |a: &Path, b: &Path| {
        if cfg!(windows) { a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy()) } else { a == b }
    };
    let bin = trash::os_limited::list().map_err(|e| format!("Could not read the recycle bin: {e}"))?;
    let mut chosen = Vec::new();
    let mut names = Vec::new();
    for path in paths {
        let newest = bin.iter().filter(|item| same(&item.original_path(), path)).max_by_key(|item| item.time_deleted);
        if let Some(item) = newest {
            chosen.push(item.clone());
            names.push(item.name.to_string_lossy().into_owned());
        }
    }
    let missing = paths.len() - chosen.len();
    if !chosen.is_empty() {
        trash::os_limited::restore_all(chosen).map_err(|e| format!("Could not restore from the recycle bin: {e}"))?;
    }
    if missing > 0 {
        return Err(format!("{missing} item(s) are no longer in the recycle bin."));
    }
    Ok(names)
}

fn total_size(paths: &[PathBuf], cancel: &AtomicBool) -> u64 {
    fn walk(p: &Path, cancel: &AtomicBool) -> u64 {
        if cancel.load(Ordering::Relaxed) {
            return 0;
        }
        let Ok(md) = fs::symlink_metadata(p) else { return 0 };
        if !md.is_dir() {
            return md.len();
        }
        let Ok(rd) = fs::read_dir(p) else { return 0 };
        rd.flatten()
            .map(|e| match e.metadata() {
                Ok(m) if m.is_dir() => walk(&e.path(), cancel),
                Ok(m) => m.len(),
                Err(_) => 0,
            })
            .sum()
    }
    paths.iter().map(|p| walk(p, cancel)).sum()
}

fn split_ext(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    }
}

/// A path in `dir` that does not exist yet, based on `name`.
/// `copy_suffix` produces "name - Copy.ext" (duplicating inside one folder);
/// otherwise clashes become "name (2).ext".
pub fn unique_name(dir: &Path, name: &str, copy_suffix: bool) -> PathBuf {
    let first = dir.join(name);
    if !copy_suffix && !exists(&first) {
        return first;
    }
    let (stem, ext) = split_ext(name);
    if copy_suffix {
        let candidate = dir.join(format!("{stem} - Copy{ext}"));
        if !exists(&candidate) {
            return candidate;
        }
    }
    let base = if copy_suffix { format!("{stem} - Copy") } else { stem.to_string() };
    (2..)
        .map(|i| dir.join(format!("{base} ({i}){ext}")))
        .find(|p| !exists(p))
        .expect("an unused name exists")
}

fn exists(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("blitz-ops-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn run(kind: OpKind) -> Finished {
        start(kind, Context::default()).rx.recv().unwrap()
    }

    #[test]
    fn unique_names() {
        let d = scratch("names");
        fs::write(d.join("a.txt"), b"1").unwrap();
        assert_eq!(unique_name(&d, "b.txt", false), d.join("b.txt"));
        assert_eq!(unique_name(&d, "a.txt", false), d.join("a (2).txt"));
        assert_eq!(unique_name(&d, "a.txt", true), d.join("a - Copy.txt"));
        fs::write(d.join("a - Copy.txt"), b"1").unwrap();
        assert_eq!(unique_name(&d, "a.txt", true), d.join("a - Copy (2).txt"));
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn copy_move_delete() {
        let d = scratch("cmd");
        let (src, dst) = (d.join("src"), d.join("dst"));
        fs::create_dir_all(src.join("tree/deep")).unwrap();
        fs::create_dir_all(&dst).unwrap();
        fs::write(src.join("tree/deep/f.bin"), vec![7u8; 5000]).unwrap();
        fs::write(src.join("one.txt"), b"one").unwrap();

        // Copy a folder and a file.
        let r = run(OpKind::Copy { sources: vec![src.join("tree"), src.join("one.txt")], dest: dst.clone() });
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert_eq!(r.created, ["tree", "one.txt"]);
        assert_eq!(fs::read(dst.join("tree/deep/f.bin")).unwrap().len(), 5000);

        // Copying again never overwrites.
        let r = run(OpKind::Copy { sources: vec![src.join("one.txt")], dest: dst.clone() });
        assert_eq!(r.created, ["one (2).txt"]);
        assert_eq!(fs::read(dst.join("one.txt")).unwrap(), b"one");

        // Duplicate in place.
        let r = run(OpKind::Copy { sources: vec![src.join("one.txt")], dest: src.clone() });
        assert_eq!(r.created, ["one - Copy.txt"]);

        // Move.
        let r = run(OpKind::Move { sources: vec![src.join("one - Copy.txt")], dest: dst.clone() });
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert!(!src.join("one - Copy.txt").exists() && dst.join("one - Copy.txt").exists());

        // A folder cannot be copied into itself.
        let r = run(OpKind::Copy { sources: vec![src.clone()], dest: src.join("tree") });
        assert_eq!(r.errors.len(), 1);

        // Moving back to an exact path (undo), which refuses to overwrite.
        let r = run(OpKind::MoveExact { pairs: vec![(dst.join("one - Copy.txt"), src.join("back.txt"))] });
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert!(src.join("back.txt").exists() && !dst.join("one - Copy.txt").exists());
        let r = run(OpKind::MoveExact { pairs: vec![(src.join("back.txt"), src.join("one.txt"))] });
        assert_eq!(r.errors.len(), 1);
        assert!(src.join("back.txt").exists());

        // Permanent delete.
        let r = run(OpKind::Delete { paths: vec![dst.join("tree"), dst.join("one.txt")] });
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert!(!dst.join("tree").exists() && !dst.join("one.txt").exists());

        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn transfers_are_reported() {
        let d = scratch("report");
        fs::create_dir_all(d.join("to")).unwrap();
        fs::write(d.join("a.txt"), b"a").unwrap();
        let r = run(OpKind::Move { sources: vec![d.join("a.txt")], dest: d.join("to") });
        assert_eq!(r.transfers, [(d.join("a.txt"), d.join("to").join("a.txt"))]);
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn recycle_and_restore() {
        let d = scratch("bin");
        let file = d.join("recycle-me.txt");
        fs::write(&file, b"precious").unwrap();
        let r = run(OpKind::Trash { paths: vec![file.clone()] });
        if !r.errors.is_empty() {
            // No usable trash on this system (e.g. some containers): nothing to check.
            let _ = fs::remove_dir_all(&d);
            return;
        }
        assert!(!file.exists());
        let r = run(OpKind::Restore { paths: vec![file.clone()] });
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert_eq!(fs::read(&file).unwrap(), b"precious");
        fs::remove_dir_all(&d).unwrap();
    }
}
