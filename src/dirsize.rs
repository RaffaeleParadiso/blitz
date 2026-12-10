//! Total sizes of folders, worked out in the background.
//!
//! A folder's size is the sum of everything below it, which means walking the
//! whole subtree: far too slow to do while listing. So sizes are requested
//! for the folders that are actually on screen, computed by a couple of
//! worker threads (most recently requested first), cached, and written into
//! the listing as they arrive.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex};

use eframe::egui::Context;

/// Requests waiting to be worked on; older ones beyond this are dropped.
const MAX_QUEUED: usize = 400;

enum State {
    Pending,
    Done(u64),
}

struct Shared {
    stack: Mutex<Vec<(PathBuf, u64)>>,
    wake: Condvar,
    /// Bumped to make running walks give up (the cache was cleared).
    epoch: AtomicU64,
}

pub struct DirSizes {
    /// Keyed by folder path; the stamp is the folder's own modification time.
    known: HashMap<PathBuf, (i64, State)>,
    shared: Arc<Shared>,
    tx: Sender<(PathBuf, u64, u64)>,
    rx: Receiver<(PathBuf, u64, u64)>,
    started: bool,
}

impl DirSizes {
    pub fn new() -> Self {
        let (tx, rx) = channel();
        DirSizes {
            known: HashMap::new(),
            shared: Arc::new(Shared { stack: Mutex::new(Vec::new()), wake: Condvar::new(), epoch: AtomicU64::new(0) }),
            tx,
            rx,
            started: false,
        }
    }

    /// The size of `folder` if known; otherwise asks for it and returns `None`.
    pub fn get(&mut self, folder: &Path, modified: i64, ctx: &Context) -> Option<u64> {
        match self.known.get(folder) {
            Some((stamp, State::Done(size))) if *stamp == modified => return Some(*size),
            Some((stamp, State::Pending)) if *stamp == modified => return None,
            _ => {}
        }
        self.known.insert(folder.to_path_buf(), (modified, State::Pending));
        if !self.started {
            self.started = true;
            for i in 0..3 {
                let (shared, tx, ctx) = (self.shared.clone(), self.tx.clone(), ctx.clone());
                std::thread::Builder::new().name(format!("dirsize{i}")).spawn(move || worker(shared, tx, ctx)).ok();
            }
        }
        let epoch = self.shared.epoch.load(Ordering::Relaxed);
        let dropped = {
            let mut stack = self.shared.stack.lock().unwrap_or_else(|e| e.into_inner());
            stack.push((folder.to_path_buf(), epoch));
            if stack.len() > MAX_QUEUED { Some(stack.remove(0)) } else { None }
        };
        if let Some((old, _)) = dropped {
            if matches!(self.known.get(&old), Some((_, State::Pending))) {
                self.known.remove(&old);
            }
        }
        self.shared.wake.notify_one();
        None
    }

    /// The size of `folder` if it has been worked out; asks for nothing.
    pub fn known(&self, folder: &Path, modified: i64) -> Option<u64> {
        match self.known.get(folder) {
            Some((stamp, State::Done(size))) if *stamp == modified => Some(*size),
            _ => None,
        }
    }

    /// Sizes that finished since the last call.
    pub fn poll(&mut self) -> Vec<(PathBuf, u64)> {
        let epoch = self.shared.epoch.load(Ordering::Relaxed);
        let mut fresh = Vec::new();
        while let Ok((path, size, from_epoch)) = self.rx.try_recv() {
            if from_epoch != epoch {
                continue; // computed before the cache was cleared
            }
            if let Some(slot) = self.known.get_mut(&path) {
                slot.1 = State::Done(size);
                fresh.push((path, size));
            }
        }
        fresh
    }

    /// Forgets everything (after a refresh: the numbers may be stale).
    pub fn clear(&mut self) {
        self.known.clear();
        self.shared.epoch.fetch_add(1, Ordering::Relaxed);
        self.shared.stack.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
}

fn worker(shared: Arc<Shared>, tx: Sender<(PathBuf, u64, u64)>, ctx: Context) {
    loop {
        let (folder, epoch) = {
            let mut stack = shared.stack.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                match stack.pop() {
                    Some(job) => break job,
                    None => stack = shared.wake.wait(stack).unwrap_or_else(|e| e.into_inner()),
                }
            }
        };
        let size = total(&folder, &shared.epoch, epoch);
        if tx.send((folder, size, epoch)).is_err() {
            return;
        }
        ctx.request_repaint();
    }
}

/// Adds up the files below `folder` without following links (so a link loop
/// cannot trap it, and a linked folder is not counted twice).
pub fn total(folder: &Path, epoch: &AtomicU64, mine: u64) -> u64 {
    let mut sum = 0u64;
    let mut pending = vec![folder.to_path_buf()];
    while let Some(dir) = pending.pop() {
        if epoch.load(Ordering::Relaxed) != mine {
            return sum;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let Ok(kind) = entry.file_type() else { continue };
            if kind.is_dir() {
                pending.push(entry.path());
            } else if kind.is_file() {
                sum += entry.metadata().map(|m| m.len()).unwrap_or(0);
            }
        }
    }
    sum
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adds_up_a_tree() {
        let d = std::env::temp_dir().join(format!("blitz-dirsize-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("a/b")).unwrap();
        std::fs::write(d.join("one.bin"), vec![0u8; 1000]).unwrap();
        std::fs::write(d.join("a/two.bin"), vec![0u8; 250]).unwrap();
        std::fs::write(d.join("a/b/three.bin"), vec![0u8; 7]).unwrap();
        let epoch = AtomicU64::new(0);
        assert_eq!(total(&d, &epoch, 0), 1257);
        assert_eq!(total(&d.join("a"), &epoch, 0), 257);
        // A cleared cache stops the walk early.
        assert_eq!(total(&d, &epoch, 99), 0);
        std::fs::remove_dir_all(&d).unwrap();
    }
}
