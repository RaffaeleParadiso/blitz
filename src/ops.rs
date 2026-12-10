//! File operations (copy, move, delete, recycle) run on a worker thread with
//! live progress and cancellation.
//!
//! Every operation reports what it did as a list of reversible [`Atom`]s, so
//! the history can undo and redo it. Nothing is overwritten silently: a name
//! clash is put to the user (replace / skip / keep both), and a file that is
//! replaced or "permanently" deleted is first moved to a holding area where
//! undo can still reach it.

use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};

use eframe::egui::Context;

/// What to do when the destination already has an item of the same name.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Clash {
    /// Stop and ask the user (the answer arrives through [`Running::answer`]).
    Ask,
    /// Keep the existing item and give the new one a unique name.
    KeepBoth,
    /// Replace files; merge folders, replacing the files inside that clash.
    Replace,
    /// Leave the existing item alone and do not bring the new one over.
    Skip,
}

/// One name that exists on both sides, shown in the "already here" dialog.
#[derive(Clone, Debug, PartialEq)]
pub struct ClashInfo {
    pub name: String,
    pub is_dir: bool,
    /// Size and modification time (unix seconds) of the item already in the destination.
    pub existing: (u64, i64),
    /// The same for the item being brought in.
    pub incoming: (u64, i64),
}

/// The reply to a clash question: one choice for everything, which a choice
/// for an individual name overrides.
#[derive(Clone, Debug)]
pub struct ClashAnswer {
    pub all: Clash,
    pub each: std::collections::HashMap<String, Clash>,
}

impl ClashAnswer {
    #[cfg(test)]
    pub fn all(choice: Clash) -> Self {
        ClashAnswer { all: choice, each: std::collections::HashMap::new() }
    }
}

/// One reversible thing an operation did.
#[derive(Clone, PartialEq, Debug)]
pub enum Atom {
    /// Moved or renamed: was at `.0`, is now at `.1`.
    Move(PathBuf, PathBuf),
    /// A new item appeared (a copy, a new folder). Undo recycles it.
    Create(PathBuf),
    /// Sent to the recycle bin. Undo restores it.
    Trash(PathBuf),
}

#[derive(Clone)]
pub enum OpKind {
    Copy { sources: Vec<PathBuf>, dest: PathBuf, clash: Clash },
    Move { sources: Vec<PathBuf>, dest: PathBuf, clash: Clash },
    /// Send to the recycle bin / trash.
    Trash { paths: Vec<PathBuf> },
    /// Delete without the recycle bin. Where a holding area is available the
    /// items wait there, so the delete can still be undone for a while.
    Delete { paths: Vec<PathBuf> },
    /// Unpack each archive into a new folder beside it (in `dest`).
    Extract { archives: Vec<PathBuf>, dest: PathBuf },
    /// Unpack only `inner` (paths inside `archive`) into the folder `dest`;
    /// `bytes` is their total size, for the progress bar.
    ExtractItems { archive: PathBuf, inner: Vec<String>, dest: PathBuf, bytes: u64 },
    /// Pack `sources` into a new zip file at `target`.
    Compress { sources: Vec<PathBuf>, target: PathBuf },
    /// Change what is inside the zip `archive`.
    ChangeZip { archive: PathBuf, change: crate::archive::Change },
    /// Replay recorded atoms: forwards (redo) or backwards (undo).
    Replay { atoms: Vec<Atom>, backward: bool },
    /// Work on a server reached over SFTP, or a copy to or from one.
    Remote(crate::remote::Job),
}

impl OpKind {
    pub fn title(&self) -> &'static str {
        match self {
            OpKind::Copy { .. } => "Copying",
            OpKind::Move { .. } => "Moving",
            OpKind::Trash { .. } => "Recycling",
            OpKind::Delete { .. } => "Deleting",
            OpKind::Extract { .. } => "Extracting",
            OpKind::ExtractItems { .. } => "Unpacking",
            OpKind::Compress { .. } => "Compressing",
            OpKind::ChangeZip { .. } => "Updating the archive",
            OpKind::Replay { backward: true, .. } => "Undoing",
            OpKind::Replay { backward: false, .. } => "Redoing",
            OpKind::Remote(job) => job.title(),
        }
    }
}

#[derive(Default)]
pub struct Progress {
    pub done_bytes: AtomicU64,
    pub total_bytes: AtomicU64,
    pub done_items: AtomicU64,
    pub cancel: AtomicBool,
    /// While set, the worker waits between files (and between chunks of a large file).
    pub paused: AtomicBool,
}

#[derive(Default)]
pub struct Finished {
    pub errors: Vec<String>,
    /// Names created in the destination folder, so the UI can select them.
    pub created: Vec<String>,
    /// Everything that was done, in order, for the undo history.
    pub atoms: Vec<Atom>,
    /// Some atoms point into the holding area (which is emptied later).
    pub staged: bool,
    /// Items removed for good, beyond the reach of undo.
    pub erased: u64,
    pub skipped: u64,
    pub cancelled: bool,
}

pub struct Running {
    pub title: &'static str,
    pub progress: Arc<Progress>,
    pub rx: Receiver<Finished>,
    /// Folder whose listing the operation changes.
    pub affects: Option<PathBuf>,
    /// The worker asks here when names clash: the clashing names.
    pub question: Receiver<Vec<ClashInfo>>,
    /// Reply to a question; `None` cancels the whole operation.
    pub answer: Sender<Option<ClashAnswer>>,
}

/// Starts `kind` on a worker. `holding` is a folder where replaced and
/// deleted items may wait for a possible undo (same volume only). With
/// `verify`, every copied file is read back and compared with its original.
pub fn start(kind: OpKind, holding: Option<PathBuf>, verify: bool, ctx: Context) -> Running {
    let progress = Arc::new(Progress::default());
    let (tx, rx) = channel();
    let (question_tx, question) = channel();
    let (answer, answer_rx) = channel();
    let title = kind.title();
    let affects = match &kind {
        OpKind::Copy { dest, .. } | OpKind::Move { dest, .. } | OpKind::Extract { dest, .. } | OpKind::ExtractItems { dest, .. } => Some(dest.clone()),
        OpKind::Compress { target, .. } => target.parent().map(Path::to_path_buf),
        // The folder inside the archive that the change shows up in, written
        // the way a tab names it: the archive's path, then the path inside.
        OpKind::ChangeZip { archive, change } => {
            use crate::archive::Change;
            let folder = |inner: &str| inner.rsplit_once('/').map_or(archive.clone(), |(folder, _)| archive.join(folder));
            Some(match change {
                Change::Add { folder, .. } if folder.is_empty() => archive.clone(),
                Change::Add { folder, .. } => archive.join(folder),
                Change::Rename { to, .. } => folder(to),
                Change::NewFolder(path) => folder(path),
                Change::Remove(gone) => gone.first().map_or(archive.clone(), |first| folder(first)),
            })
        }
        OpKind::Trash { paths } | OpKind::Delete { paths } => paths.first().and_then(|p| p.parent()).map(Path::to_path_buf),
        OpKind::Remote(job) => job.affects(),
        OpKind::Replay { atoms, backward } => {
            let landing = |a: &Atom| match (a, backward) {
                (Atom::Move(from, _), true) => from.clone(),
                (Atom::Move(_, to), false) => to.clone(),
                (Atom::Create(p) | Atom::Trash(p), _) => p.clone(),
            };
            atoms.first().map(landing).and_then(|p| p.parent().map(Path::to_path_buf))
        }
    };
    let p = progress.clone();
    std::thread::Builder::new()
        .name("fileop".into())
        .spawn(move || {
            let mut w = Worker {
                p,
                ctx: ctx.clone(),
                holding,
                out: Finished::default(),
                buf: Vec::new(),
                question: question_tx,
                answer: answer_rx,
                stage_seq: 0,
                each: std::collections::HashMap::new(),
                verify,
                failures: 0,
            };
            w.run(kind);
            w.out.cancelled = w.cancelled();
            let _ = tx.send(w.out);
            ctx.request_repaint();
        })
        .expect("spawn file operation thread");
    Running { title, progress, rx, affects, question, answer }
}

struct Worker {
    p: Arc<Progress>,
    ctx: Context,
    holding: Option<PathBuf>,
    out: Finished,
    buf: Vec<u8>,
    question: Sender<Vec<ClashInfo>>,
    answer: Receiver<Option<ClashAnswer>>,
    stage_seq: u32,
    /// Per-name decisions from the clash dialog, overriding the general one.
    each: std::collections::HashMap<String, Clash>,
    /// Read every copied file back and compare it with its original.
    verify: bool,
    /// How many things went wrong so far (the list of messages is cut short).
    failures: u64,
}

impl Worker {
    fn cancelled(&self) -> bool {
        self.p.cancel.load(Ordering::Relaxed)
    }

    fn fail(&mut self, path: &Path, e: impl std::fmt::Display) {
        self.failures += 1;
        if self.out.errors.len() < 50 {
            self.out.errors.push(format!("{}: {e}", path.display()));
        }
    }

    /// Waits here while the user has paused the operation.
    fn pause_point(&self) {
        while self.p.paused.load(Ordering::Relaxed) && !self.cancelled() {
            std::thread::sleep(std::time::Duration::from_millis(60));
        }
    }

    fn tick(&self) {
        self.p.done_items.fetch_add(1, Ordering::Relaxed);
        self.ctx.request_repaint();
    }

    fn run(&mut self, kind: OpKind) {
        match kind {
            OpKind::Copy { sources, dest, clash } => {
                let Some(clash) = self.settle(&sources, &dest, clash) else { return };
                self.p.total_bytes.store(total_size(&sources, &self.p.cancel) * self.passes(), Ordering::Relaxed);
                for src in sources {
                    if self.cancelled() {
                        break;
                    }
                    self.transfer(&src, &dest, false, clash, true);
                    self.tick();
                }
            }
            OpKind::Move { sources, dest, clash } => {
                let Some(clash) = self.settle(&sources, &dest, clash) else { return };
                for src in sources {
                    if self.cancelled() {
                        break;
                    }
                    self.transfer(&src, &dest, true, clash, true);
                    self.tick();
                }
            }
            OpKind::Trash { paths } => match trash::delete_all(&paths) {
                Ok(()) => {
                    self.p.done_items.store(paths.len() as u64, Ordering::Relaxed);
                    self.out.atoms.extend(paths.into_iter().map(Atom::Trash));
                }
                Err(e) => self.out.errors.push(format!("Could not move to the recycle bin: {e}")),
            },
            OpKind::Delete { paths } => {
                for p in paths {
                    if self.cancelled() {
                        break;
                    }
                    if !self.stage_away(&p) {
                        match erase(&p) {
                            Ok(()) => self.out.erased += 1,
                            Err(e) => self.fail(&p, e),
                        }
                    }
                    self.tick();
                }
            }
            OpKind::Extract { archives, dest } => {
                for archive in archives {
                    if self.cancelled() {
                        break;
                    }
                    let name = archive.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    let target = unique_name(&dest, crate::archive::base_name(&name), false);
                    match crate::archive::extract(&archive, &target, &self.p.cancel, &self.p.done_bytes) {
                        Ok(()) => {
                            if let Some(n) = target.file_name() {
                                self.out.created.push(n.to_string_lossy().into_owned());
                            }
                            self.out.atoms.push(Atom::Create(target));
                        }
                        Err(e) => self.fail(&archive, e),
                    }
                    self.tick();
                }
            }
            OpKind::ExtractItems { archive, inner, dest, bytes } => {
                self.p.total_bytes.store(bytes, Ordering::Relaxed);
                match crate::archive::extract_items(&archive, &inner, &dest, &self.p.cancel, &self.p.done_bytes) {
                    // After a cancel this names what had been started, so undo can clear it away.
                    Ok(made) => {
                        for path in made {
                            if let Some(n) = path.file_name() {
                                self.out.created.push(n.to_string_lossy().into_owned());
                            }
                            self.out.atoms.push(Atom::Create(path));
                        }
                    }
                    Err(e) => self.fail(&archive, e),
                }
                self.tick();
            }
            OpKind::Compress { sources, target } => {
                self.p.total_bytes.store(total_size(&sources, &self.p.cancel), Ordering::Relaxed);
                match crate::archive::compress(&sources, &target, &self.p.cancel, &self.p.done_bytes) {
                    Ok(()) if !self.cancelled() => {
                        if let Some(n) = target.file_name() {
                            self.out.created.push(n.to_string_lossy().into_owned());
                        }
                        self.out.atoms.push(Atom::Create(target));
                    }
                    Ok(()) => {
                        let _ = fs::remove_file(&target);
                    }
                    Err(e) => self.fail(&target, e),
                }
                self.tick();
            }
            OpKind::ChangeZip { archive, change } => {
                let mut total = fs::metadata(&archive).map_or(0, |meta| meta.len());
                if let crate::archive::Change::Add { sources, .. } = &change {
                    total += total_size(sources, &self.p.cancel);
                }
                self.p.total_bytes.store(total, Ordering::Relaxed);
                match crate::archive::change(&archive, &change, &self.p.cancel, &self.p.done_bytes) {
                    Ok(made) => {
                        // Nothing here can be undone, so nothing is recorded for the history.
                        self.out.created.extend(made.iter().map(|path| path.rsplit('/').next().unwrap_or(path).to_string()));
                    }
                    Err(e) => self.fail(&archive, e),
                }
                self.tick();
            }
            OpKind::Replay { atoms, backward } => self.replay(atoms, backward),
            OpKind::Remote(job) => {
                // Nothing on a server can be undone, so nothing is recorded for the history.
                let done = crate::remote::run(job, &self.p, &self.ctx);
                self.out.created = done.created;
                self.out.errors = done.errors;
                self.failures = done.failures;
            }
        }
    }

    /// Resolves `Clash::Ask` by looking for clashes up front and, if there
    /// are any, asking once for all of them. `None` means "cancel".
    fn settle(&mut self, sources: &[PathBuf], dest: &Path, clash: Clash) -> Option<Clash> {
        if clash != Clash::Ask {
            return Some(clash);
        }
        let details = |p: &Path| fs::symlink_metadata(p).map(|m| (m.is_dir(), if m.is_dir() { 0 } else { m.len() }, crate::loader::unix_mtime(&m))).unwrap_or((false, 0, i64::MIN));
        let clashing: Vec<ClashInfo> = sources
            .iter()
            .filter(|s| s.parent() != Some(dest))
            .filter_map(|s| Some((s, s.file_name()?)))
            .filter(|(_, name)| exists(&dest.join(name)))
            .map(|(source, name)| {
                let (is_dir, new_size, new_time) = details(source);
                let (_, old_size, old_time) = details(&dest.join(name));
                ClashInfo { name: name.to_string_lossy().into_owned(), is_dir, existing: (old_size, old_time), incoming: (new_size, new_time) }
            })
            .collect();
        if clashing.is_empty() {
            return Some(Clash::KeepBoth);
        }
        let _ = self.question.send(clashing);
        self.ctx.request_repaint();
        match self.answer.recv() {
            Ok(Some(reply)) if reply.all != Clash::Ask => {
                self.each = reply.each;
                Some(reply.all)
            }
            _ => {
                self.p.cancel.store(true, Ordering::Relaxed);
                None
            }
        }
    }

    /// Copies or moves one item into `dest_dir`. `top` marks the items the
    /// user picked (as opposed to children met while merging folders).
    fn transfer(&mut self, src: &Path, dest_dir: &Path, is_move: bool, clash: Clash, top: bool) {
        let Some(name) = src.file_name() else { return };
        if dest_dir.starts_with(src) {
            self.fail(src, "the destination is inside the source folder");
            return;
        }
        let same_dir = src.parent() == Some(dest_dir);
        if is_move && same_dir {
            return; // moving something onto itself is a no-op
        }
        let direct = dest_dir.join(name);
        let name = name.to_string_lossy();
        self.pause_point();
        // A choice made for this particular name wins over the general one.
        let clash = if top { self.each.get(name.as_ref()).copied().filter(|c| *c != Clash::Ask).unwrap_or(clash) } else { clash };
        let target = if same_dir {
            unique_name(dest_dir, &name, true) // duplicate in place: "name - Copy"
        } else if !exists(&direct) {
            direct
        } else {
            match clash {
                Clash::Skip => {
                    self.out.skipped += 1;
                    return;
                }
                Clash::Replace => {
                    let (src_dir, dst_dir) = (is_real_dir(src), is_real_dir(&direct));
                    if src_dir && dst_dir {
                        self.merge(src, &direct, is_move, top);
                        return;
                    }
                    if src_dir != dst_dir {
                        // A file cannot replace a folder or the other way round.
                        unique_name(dest_dir, &name, false)
                    } else {
                        // Set the old file aside for undo; failing that, it is gone.
                        if !self.stage_away(&direct) {
                            if let Err(e) = erase(&direct) {
                                self.fail(&direct, e);
                                return;
                            }
                            self.out.erased += 1;
                        }
                        direct
                    }
                }
                Clash::KeepBoth | Clash::Ask => unique_name(dest_dir, &name, false),
            }
        };
        let result = if is_move { self.move_path(src, &target) } else { self.copy_tree(src, &target) };
        match result {
            Ok(()) => {
                if top {
                    if let Some(n) = target.file_name() {
                        self.out.created.push(n.to_string_lossy().into_owned());
                    }
                }
                self.out.atoms.push(if is_move { Atom::Move(src.to_path_buf(), target) } else { Atom::Create(target) });
            }
            Err(e) => self.fail(src, e),
        }
    }

    /// Brings the contents of folder `src` into the existing folder `dst`.
    fn merge(&mut self, src: &Path, dst: &Path, is_move: bool, top: bool) {
        let children: Vec<PathBuf> = match fs::read_dir(src) {
            Ok(rd) => rd.flatten().map(|e| e.path()).collect(),
            Err(e) => return self.fail(src, e),
        };
        for child in children {
            if self.cancelled() {
                return;
            }
            self.transfer(&child, dst, is_move, Clash::Replace, false);
        }
        if is_move {
            let _ = fs::remove_dir(src); // only succeeds once it is empty
        }
        if top {
            if let Some(n) = dst.file_name() {
                self.out.created.push(n.to_string_lossy().into_owned());
            }
        }
    }

    /// Moves `path` into the holding area so that undo can bring it back.
    /// False if there is no holding area or it is on another volume.
    fn stage_away(&mut self, path: &Path) -> bool {
        let (Some(root), Some(name)) = (&self.holding, path.file_name()) else { return false };
        self.stage_seq += 1;
        let slot = root.join(format!("{}-{}", self.stage_seq, unique_stamp()));
        if fs::create_dir_all(&slot).is_err() {
            return false;
        }
        let target = slot.join(name);
        if fs::rename(path, &target).is_err() {
            let _ = fs::remove_dir(&slot);
            return false;
        }
        self.out.atoms.push(Atom::Move(path.to_path_buf(), target));
        self.out.staged = true;
        true
    }

    /// Runs recorded atoms again (redo) or reverses them, last first (undo).
    fn replay(&mut self, atoms: Vec<Atom>, backward: bool) {
        enum Act {
            Move(PathBuf, PathBuf),
            Recycle(PathBuf),
            Restore(PathBuf),
        }
        let acts: Vec<Act> = if backward {
            atoms
                .into_iter()
                .rev()
                .map(|a| match a {
                    Atom::Move(was, now) => Act::Move(now, was),
                    Atom::Create(p) => Act::Recycle(p),
                    Atom::Trash(p) => Act::Restore(p),
                })
                .collect()
        } else {
            atoms
                .into_iter()
                .map(|a| match a {
                    Atom::Move(from, to) => Act::Move(from, to),
                    Atom::Create(p) => Act::Restore(p),
                    Atom::Trash(p) => Act::Recycle(p),
                })
                .collect()
        };

        // Recycle-bin work is done in batches of neighbouring atoms.
        let mut i = 0;
        while i < acts.len() && !self.cancelled() {
            match &acts[i] {
                Act::Move(from, to) => {
                    if exists(to) {
                        self.fail(to, "something with this name is already there");
                    } else {
                        if let Some(parent) = to.parent() {
                            let _ = fs::create_dir_all(parent);
                        }
                        match self.move_path(from, to) {
                            Ok(()) => {
                                if let Some(n) = to.file_name() {
                                    self.out.created.push(n.to_string_lossy().into_owned());
                                }
                            }
                            Err(e) => self.fail(from, e),
                        }
                    }
                    self.tick();
                    i += 1;
                }
                Act::Recycle(_) => {
                    let mut batch = Vec::new();
                    while let Some(Act::Recycle(p)) = acts.get(i) {
                        batch.push(p.clone());
                        i += 1;
                    }
                    match trash::delete_all(&batch) {
                        Ok(()) => {
                            self.p.done_items.fetch_add(batch.len() as u64, Ordering::Relaxed);
                        }
                        Err(e) => self.out.errors.push(format!("Could not move to the recycle bin: {e}")),
                    }
                }
                Act::Restore(_) => {
                    let mut batch = Vec::new();
                    while let Some(Act::Restore(p)) = acts.get(i) {
                        batch.push(p.clone());
                        i += 1;
                    }
                    match restore_from_trash(&batch) {
                        Ok(names) => {
                            self.p.done_items.fetch_add(names.len() as u64, Ordering::Relaxed);
                            self.out.created.extend(names);
                        }
                        Err(e) => self.out.errors.push(e),
                    }
                }
            }
        }
    }

    /// Moves `src` to exactly `target`: an instant rename when both are on
    /// one volume, otherwise copy and then remove the original.
    fn move_path(&mut self, src: &Path, target: &Path) -> io::Result<()> {
        if fs::rename(src, target).is_ok() {
            return Ok(());
        }
        self.p.total_bytes.fetch_add(total_size(&[src.to_path_buf()], &self.p.cancel) * self.passes(), Ordering::Relaxed);
        let failures = self.failures;
        self.copy_tree(src, target)?;
        if self.cancelled() {
            return Ok(());
        }
        // The original goes only when all of it has arrived.
        if self.failures > failures {
            return Err(io::Error::other("not everything could be copied, so the original was left where it is"));
        }
        erase(src)
    }

    /// How many times each byte of a copy is read: once, or twice when copies are checked.
    fn passes(&self) -> u64 {
        if self.verify { 2 } else { 1 }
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
            self.pause_point();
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
        self.write_copy(src, dst, len)?;
        if !self.verify || self.cancelled() {
            return Ok(());
        }
        let p = self.p.clone();
        let go_on = || {
            while p.paused.load(Ordering::Relaxed) && !p.cancel.load(Ordering::Relaxed) {
                std::thread::sleep(std::time::Duration::from_millis(60));
            }
            !p.cancel.load(Ordering::Relaxed)
        };
        let counted = |n: u64| {
            p.done_bytes.fetch_add(n, Ordering::Relaxed);
        };
        match same_content(src, dst, &go_on, &counted) {
            Ok(Some(true)) => Ok(()),
            // Cancelled half way: the copy stays unchecked, like any other cancelled copy stays partial.
            Ok(None) => Ok(()),
            Ok(Some(false)) => {
                let _ = fs::remove_file(dst);
                Err(io::Error::other("the copy differs from the original and was removed"))
            }
            Err(e) => Err(io::Error::other(format!("the copy could not be checked against the original: {e}"))),
        }
    }

    fn write_copy(&mut self, src: &Path, dst: &Path, len: u64) -> io::Result<()> {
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
            self.pause_point();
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

/// How much is compared at a time when a copy is checked. A multiple of
/// every usual sector size, which reading past the cache asks for.
const CHECK_CHUNK: usize = 4 * 1024 * 1024;

/// Opens a file for reading past the system's cache, so that what comes back
/// is what the disk holds and not what was just written to memory.
#[cfg(windows)]
fn open_uncached(path: &Path) -> io::Result<fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_FLAG_NO_BUFFERING: u32 = 0x2000_0000;
    const FILE_FLAG_SEQUENTIAL_SCAN: u32 = 0x0800_0000;
    fs::OpenOptions::new().read(true).custom_flags(FILE_FLAG_NO_BUFFERING | FILE_FLAG_SEQUENTIAL_SCAN).open(path)
}

#[cfg(not(windows))]
fn open_uncached(path: &Path) -> io::Result<fs::File> {
    // Without a portable way past the cache, at least everything is on its way to the disk first.
    let file = fs::File::open(path)?;
    let _ = file.sync_all();
    Ok(file)
}

/// Reads until `want` bytes have come or the file ends; how many came. Every
/// request offers the whole of `buf`, which reading past the cache asks for.
fn read_upto(file: &mut fs::File, buf: &mut [u8], want: usize) -> io::Result<usize> {
    let mut got = 0;
    while got < want {
        match file.read(&mut buf[got..]) {
            Ok(0) => break,
            Ok(n) => got += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(got)
}

/// Whether two files hold the same bytes. `go_on` is asked between chunks
/// (it may wait, and false stops the comparison: the answer is then `None`);
/// `counted` hears how many bytes of the copy have been compared.
fn same_content(original: &Path, copy: &Path, go_on: &dyn Fn() -> bool, counted: &dyn Fn(u64)) -> io::Result<Option<bool>> {
    if fs::metadata(original)?.len() != fs::metadata(copy)?.len() {
        return Ok(Some(false));
    }
    // Reading past the cache is not possible everywhere (some network and
    // virtual drives refuse it): there the ordinary way has to do.
    let mut reported = 0;
    let uncached = open_uncached(copy).and_then(|file| compare(original, file, go_on, &|n| counted(n), &mut reported));
    match uncached {
        Ok(answer) => Ok(answer),
        Err(_) => {
            let mut again = 0;
            // What the first try already reported is not reported twice.
            let skip = std::cell::Cell::new(reported);
            let tell = |n: u64| {
                let held = skip.get().min(n);
                skip.set(skip.get() - held);
                if n > held {
                    counted(n - held);
                }
            };
            compare(original, fs::File::open(copy)?, go_on, &tell, &mut again)
        }
    }
}

fn compare(original: &Path, mut copy: fs::File, go_on: &dyn Fn() -> bool, counted: &dyn Fn(u64), reported: &mut u64) -> io::Result<Option<bool>> {
    let mut left = fs::metadata(original)?.len();
    let mut original = fs::File::open(original)?;
    // Reading past the cache wants its memory on a sector boundary.
    const ALIGN: usize = 4096;
    let mut a = vec![0u8; CHECK_CHUNK];
    let mut raw = vec![0u8; CHECK_CHUNK + ALIGN];
    let start = raw.as_ptr().align_offset(ALIGN);
    let b = &mut raw[start..start + CHECK_CHUNK];
    while left > 0 {
        if !go_on() {
            return Ok(None);
        }
        let want = left.min(CHECK_CHUNK as u64) as usize;
        let got = read_upto(&mut original, &mut a[..want], want)?;
        let other = read_upto(&mut copy, b, want)?;
        if got != want || other < want || a[..want] != b[..want] {
            return Ok(Some(false));
        }
        counted(want as u64);
        *reported += want as u64;
        left -= want as u64;
    }
    Ok(Some(true))
}

/// Removes a file or a whole folder for good.
pub fn erase(path: &Path) -> io::Result<()> {
    if is_real_dir(path) { fs::remove_dir_all(path) } else { fs::remove_file(path) }
}

/// A directory, not a link to one (links are removed as files, never followed).
fn is_real_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).map(|m| m.is_dir()).unwrap_or(false)
}

fn unique_stamp() -> u128 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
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
        Some(i) if i > 0 => {
            // "backup.tar.gz" ends in ".tar.gz", not just ".gz".
            let stem = &name[..i];
            match stem.len().checked_sub(4) {
                Some(j) if j > 0 && stem.is_char_boundary(j) && stem[j..].eq_ignore_ascii_case(".tar") => (&name[..j], &name[j..]),
                _ => (stem, &name[i..]),
            }
        }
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
        start(kind, None, false, Context::default()).rx.recv().unwrap()
    }

    fn run_held(kind: OpKind, holding: &Path) -> Finished {
        start(kind, Some(holding.to_path_buf()), false, Context::default()).rx.recv().unwrap()
    }

    #[test]
    fn checked_copies() {
        let d = scratch("verify");
        let (src, dst) = (d.join("src"), d.join("dst"));
        fs::create_dir_all(src.join("tree")).unwrap();
        fs::create_dir_all(&dst).unwrap();
        // More than one chunk, and not a whole number of them.
        let big: Vec<u8> = (0..CHECK_CHUNK + 12_345).map(|i| (i % 251) as u8).collect();
        fs::write(src.join("tree/big.bin"), &big).unwrap();
        fs::write(src.join("tree/empty"), b"").unwrap();
        fs::write(src.join("one.txt"), b"one").unwrap();

        // A checked copy arrives whole, and the progress counts both passes.
        let op = start(copy(vec![src.join("tree"), src.join("one.txt")], &dst, Clash::KeepBoth), None, true, Context::default());
        let r = op.rx.recv().unwrap();
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert_eq!(fs::read(dst.join("tree/big.bin")).unwrap(), big);
        let twice = 2 * (big.len() as u64 + 3);
        assert_eq!(op.progress.total_bytes.load(Ordering::Relaxed), twice);
        assert_eq!(op.progress.done_bytes.load(Ordering::Relaxed), twice);

        // The comparison itself: equal, one byte off at the very end, shorter, and stopped.
        let yes = || true;
        let quiet = |_: u64| {};
        let same = |a: &Path, b: &Path| same_content(a, b, &yes, &quiet).unwrap();
        assert_eq!(same(&src.join("tree/big.bin"), &dst.join("tree/big.bin")), Some(true));
        assert_eq!(same(&src.join("tree/empty"), &dst.join("tree/empty")), Some(true));
        let mut off = big.clone();
        *off.last_mut().unwrap() ^= 1;
        fs::write(d.join("off.bin"), &off).unwrap();
        assert_eq!(same(&src.join("tree/big.bin"), &d.join("off.bin")), Some(false));
        fs::write(d.join("short.bin"), &big[..big.len() - 1]).unwrap();
        assert_eq!(same(&src.join("tree/big.bin"), &d.join("short.bin")), Some(false));
        assert_eq!(same_content(&src.join("tree/big.bin"), &dst.join("tree/big.bin"), &|| false, &quiet).unwrap(), None);
        fs::remove_dir_all(&d).unwrap();
    }

    fn copy(sources: Vec<PathBuf>, dest: &Path, clash: Clash) -> OpKind {
        OpKind::Copy { sources, dest: dest.to_path_buf(), clash }
    }

    fn mv(sources: Vec<PathBuf>, dest: &Path, clash: Clash) -> OpKind {
        OpKind::Move { sources, dest: dest.to_path_buf(), clash }
    }

    fn text(p: &Path) -> String {
        fs::read_to_string(p).unwrap()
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
        fs::write(d.join("pack.tar.gz"), b"1").unwrap();
        assert_eq!(unique_name(&d, "pack.tar.gz", false), d.join("pack (2).tar.gz"));
        assert_eq!(split_ext(".tar.gz"), (".tar", ".gz"));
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
        let r = run(copy(vec![src.join("tree"), src.join("one.txt")], &dst, Clash::KeepBoth));
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert_eq!(r.created, ["tree", "one.txt"]);
        assert_eq!(r.atoms, [Atom::Create(dst.join("tree")), Atom::Create(dst.join("one.txt"))]);
        assert_eq!(fs::read(dst.join("tree/deep/f.bin")).unwrap().len(), 5000);

        // "Keep both" never overwrites.
        let r = run(copy(vec![src.join("one.txt")], &dst, Clash::KeepBoth));
        assert_eq!(r.created, ["one (2).txt"]);
        assert_eq!(text(&dst.join("one.txt")), "one");

        // Duplicate in place.
        let r = run(copy(vec![src.join("one.txt")], &src, Clash::Replace));
        assert_eq!(r.created, ["one - Copy.txt"]);

        // Move.
        let r = run(mv(vec![src.join("one - Copy.txt")], &dst, Clash::KeepBoth));
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert_eq!(r.atoms, [Atom::Move(src.join("one - Copy.txt"), dst.join("one - Copy.txt"))]);
        assert!(!src.join("one - Copy.txt").exists() && dst.join("one - Copy.txt").exists());

        // A folder cannot be copied into itself.
        let r = run(copy(vec![src.clone()], &src.join("tree"), Clash::KeepBoth));
        assert_eq!(r.errors.len(), 1);

        // Delete with no holding area really erases.
        let r = run(OpKind::Delete { paths: vec![dst.join("tree"), dst.join("one.txt")] });
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert_eq!((r.erased, r.atoms.len()), (2, 0));
        assert!(!dst.join("tree").exists() && !dst.join("one.txt").exists());

        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn skip_and_replace() {
        let d = scratch("clash");
        let (src, dst, hold) = (d.join("src"), d.join("dst"), d.join("hold"));
        for dir in [&src, &dst, &hold] {
            fs::create_dir_all(dir).unwrap();
        }
        fs::write(src.join("a.txt"), "new a").unwrap();
        fs::write(src.join("b.txt"), "new b").unwrap();
        fs::write(dst.join("a.txt"), "old a").unwrap();

        // Skip leaves the existing file and still brings the rest.
        let r = run(copy(vec![src.join("a.txt"), src.join("b.txt")], &dst, Clash::Skip));
        assert_eq!((r.skipped, r.created.as_slice()), (1, ["b.txt".to_string()].as_slice()));
        assert_eq!(text(&dst.join("a.txt")), "old a");

        // Replace swaps the file, and undo puts the old one back.
        let r = run_held(copy(vec![src.join("a.txt")], &dst, Clash::Replace), &hold);
        assert!(r.errors.is_empty() && r.staged, "{:?}", r.errors);
        assert_eq!(text(&dst.join("a.txt")), "new a");
        let undo = run(OpKind::Replay { atoms: r.atoms.clone(), backward: true });
        if undo.errors.is_empty() {
            assert_eq!(text(&dst.join("a.txt")), "old a");
        }

        // Without a holding area the replaced file is counted as erased.
        fs::write(dst.join("b.txt"), "old b").unwrap();
        let r = run(mv(vec![src.join("b.txt")], &dst, Clash::Replace));
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert_eq!((r.erased, text(&dst.join("b.txt")).as_str()), (1, "new b"));
        assert!(!src.join("b.txt").exists());
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn replace_merges_folders() {
        let d = scratch("merge");
        let (src, dst) = (d.join("src/album"), d.join("dst/album"));
        fs::create_dir_all(src.join("sub")).unwrap();
        fs::create_dir_all(dst.join("sub")).unwrap();
        fs::write(src.join("same.txt"), "new").unwrap();
        fs::write(src.join("only-src.txt"), "s").unwrap();
        fs::write(src.join("sub/deep.txt"), "new deep").unwrap();
        fs::write(dst.join("same.txt"), "old").unwrap();
        fs::write(dst.join("only-dst.txt"), "d").unwrap();
        fs::write(dst.join("sub/deep.txt"), "old deep").unwrap();

        let r = run(mv(vec![src.clone()], &d.join("dst"), Clash::Replace));
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert_eq!(r.created, ["album"]);
        assert_eq!(text(&dst.join("same.txt")), "new");
        assert_eq!(text(&dst.join("sub/deep.txt")), "new deep");
        assert!(dst.join("only-src.txt").exists() && dst.join("only-dst.txt").exists());
        assert!(!src.exists(), "the emptied source folder is removed");
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn asking_waits_for_an_answer() {
        let d = scratch("ask");
        let (src, dst) = (d.join("src"), d.join("dst"));
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(&dst).unwrap();
        fs::write(src.join("a.txt"), "new").unwrap();
        fs::write(dst.join("a.txt"), "old").unwrap();

        // Answered "skip".
        let op = start(copy(vec![src.join("a.txt")], &dst, Clash::Ask), None, false, Context::default());
        let asked = op.question.recv().unwrap();
        assert_eq!((asked.len(), asked[0].name.as_str(), asked[0].existing.0, asked[0].incoming.0), (1, "a.txt", 3, 3));
        op.answer.send(Some(ClashAnswer::all(Clash::Skip))).unwrap();
        assert_eq!(op.rx.recv().unwrap().skipped, 1);

        // One answer for the rest, another for a single name; what does not clash is just copied.
        for (name, body) in [("b.txt", "new b"), ("c.txt", "new c")] {
            fs::write(src.join(name), body).unwrap();
        }
        fs::write(dst.join("b.txt"), "old b").unwrap();
        let all = vec![src.join("a.txt"), src.join("b.txt"), src.join("c.txt")];
        let op = start(copy(all, &dst, Clash::Ask), None, false, Context::default());
        let asked: Vec<String> = op.question.recv().unwrap().into_iter().map(|c| c.name).collect();
        assert_eq!(asked, ["a.txt", "b.txt"]);
        let each = [("a.txt".to_string(), Clash::KeepBoth)].into_iter().collect();
        op.answer.send(Some(ClashAnswer { all: Clash::Skip, each })).unwrap();
        let r = op.rx.recv().unwrap();
        assert_eq!(r.skipped, 1);
        assert_eq!((text(&dst.join("a.txt")).as_str(), text(&dst.join("a (2).txt")).as_str()), ("old", "new"));
        assert_eq!((text(&dst.join("b.txt")).as_str(), text(&dst.join("c.txt")).as_str()), ("old b", "new c"));
        fs::remove_file(dst.join("a (2).txt")).unwrap();
        fs::remove_file(dst.join("c.txt")).unwrap();
        fs::remove_file(dst.join("b.txt")).unwrap();
        for name in ["b.txt", "c.txt"] {
            fs::remove_file(src.join(name)).unwrap();
        }

        // Dismissed: nothing happens.
        let op = start(copy(vec![src.join("a.txt")], &dst, Clash::Ask), None, false, Context::default());
        op.question.recv().unwrap();
        op.answer.send(None).unwrap();
        let r = op.rx.recv().unwrap();
        assert!(r.cancelled && r.atoms.is_empty());
        assert_eq!(text(&dst.join("a.txt")), "old");

        // No clash, no question.
        fs::write(src.join("fresh.txt"), "x").unwrap();
        let op = start(copy(vec![src.join("fresh.txt")], &dst, Clash::Ask), None, false, Context::default());
        assert_eq!(op.rx.recv().unwrap().created, ["fresh.txt"]);
        assert!(op.question.try_recv().is_err());
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn delete_can_be_held_for_undo() {
        let d = scratch("hold");
        let hold = d.join("hold");
        fs::create_dir_all(d.join("folder")).unwrap();
        fs::write(d.join("folder/inner.txt"), "in").unwrap();
        fs::write(d.join("f.txt"), "f").unwrap();

        let r = run_held(OpKind::Delete { paths: vec![d.join("folder"), d.join("f.txt")] }, &hold);
        assert!(r.errors.is_empty() && r.staged, "{:?}", r.errors);
        assert_eq!((r.erased, r.atoms.len()), (0, 2));
        assert!(!d.join("folder").exists() && !d.join("f.txt").exists());

        // Undo brings both back; redo removes them again.
        let undo = run(OpKind::Replay { atoms: r.atoms.clone(), backward: true });
        assert!(undo.errors.is_empty(), "{:?}", undo.errors);
        assert_eq!(text(&d.join("folder/inner.txt")), "in");
        assert_eq!(text(&d.join("f.txt")), "f");
        let redo = run(OpKind::Replay { atoms: r.atoms, backward: false });
        assert!(redo.errors.is_empty(), "{:?}", redo.errors);
        assert!(!d.join("folder").exists() && !d.join("f.txt").exists());
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn undo_and_redo_a_move() {
        let d = scratch("replay");
        fs::create_dir_all(d.join("to")).unwrap();
        fs::write(d.join("a.txt"), b"a").unwrap();
        let r = run(mv(vec![d.join("a.txt")], &d.join("to"), Clash::KeepBoth));
        let undo = run(OpKind::Replay { atoms: r.atoms.clone(), backward: true });
        assert!(undo.errors.is_empty() && d.join("a.txt").exists() && !d.join("to/a.txt").exists());
        let redo = run(OpKind::Replay { atoms: r.atoms.clone(), backward: false });
        assert!(redo.errors.is_empty() && !d.join("a.txt").exists() && d.join("to/a.txt").exists());

        // Undo refuses to overwrite something that has since taken the old name.
        fs::write(d.join("a.txt"), b"squatter").unwrap();
        let undo = run(OpKind::Replay { atoms: r.atoms, backward: true });
        assert_eq!(undo.errors.len(), 1);
        assert_eq!(text(&d.join("a.txt")), "squatter");
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn recycle_restore_recycle() {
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
        assert_eq!(r.atoms, [Atom::Trash(file.clone())]);
        let undo = run(OpKind::Replay { atoms: r.atoms.clone(), backward: true });
        assert!(undo.errors.is_empty(), "{:?}", undo.errors);
        assert_eq!(fs::read(&file).unwrap(), b"precious");

        // Undoing a copy recycles it, and redo brings it back out of the bin.
        let made = vec![Atom::Create(file.clone())];
        let undo = run(OpKind::Replay { atoms: made.clone(), backward: true });
        assert!(undo.errors.is_empty() && !file.exists(), "{:?}", undo.errors);
        let redo = run(OpKind::Replay { atoms: made, backward: false });
        assert!(redo.errors.is_empty(), "{:?}", redo.errors);
        assert_eq!(fs::read(&file).unwrap(), b"precious");
        fs::remove_dir_all(&d).unwrap();
    }
}
