//! Image thumbnails for the icon view. Images are decoded and scaled on a
//! small pool of worker threads and uploaded as textures; the UI only ever
//! asks "is it ready yet?" and draws the generic icon until it is.
//!
//! Requests form a stack, so whatever scrolled into view most recently is
//! decoded first and requests that scrolled away long ago are dropped.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex};

use eframe::egui::{ColorImage, Context, TextureHandle, TextureOptions};

/// Longest side of a stored thumbnail, in pixels.
const THUMB_PX: u32 = 256;
/// Thumbnails kept in memory (about 250 KB of texture each at most).
const MAX_CACHED: usize = 700;
/// Requests waiting to be decoded; older ones beyond this are dropped.
const MAX_QUEUED: usize = 160;
/// Files larger than this are not decoded.
const MAX_FILE_BYTES: u64 = 200 * 1024 * 1024;

/// A file is identified by its modification time and size, so an edited
/// image gets a fresh thumbnail.
type Stamp = (i64, u64);

enum State {
    Pending,
    Ready(TextureHandle),
    Failed,
}

struct Slot {
    stamp: Stamp,
    state: State,
    last_used: u64,
}

struct Job {
    path: PathBuf,
    stamp: Stamp,
}

struct Shared {
    stack: Mutex<Vec<Job>>,
    wake: Condvar,
}

pub struct Thumbs {
    slots: HashMap<PathBuf, Slot>,
    shared: Arc<Shared>,
    tx: Sender<(PathBuf, Stamp, Option<TextureHandle>)>,
    rx: Receiver<(PathBuf, Stamp, Option<TextureHandle>)>,
    workers_started: bool,
    frame: u64,
}

/// Formats we can decode.
pub fn supported(ext: &str) -> bool {
    const EXTS: [&str; 9] = ["png", "jpg", "jpeg", "gif", "bmp", "webp", "ico", "tif", "tiff"];
    EXTS.iter().any(|e| e.eq_ignore_ascii_case(ext))
}

impl Thumbs {
    pub fn new() -> Self {
        let (tx, rx) = channel();
        Thumbs {
            slots: HashMap::new(),
            shared: Arc::new(Shared { stack: Mutex::new(Vec::new()), wake: Condvar::new() }),
            tx,
            rx,
            workers_started: false,
            frame: 0,
        }
    }

    /// Call once per frame: collects finished thumbnails and trims the cache.
    pub fn poll(&mut self) {
        self.frame += 1;
        while let Ok((path, stamp, texture)) = self.rx.try_recv() {
            if let Some(slot) = self.slots.get_mut(&path) {
                if slot.stamp == stamp {
                    slot.state = match texture {
                        Some(t) => State::Ready(t),
                        None => State::Failed,
                    };
                }
            }
        }
        if self.slots.len() > MAX_CACHED {
            // Drop the least recently shown quarter.
            let mut ages: Vec<u64> = self.slots.values().map(|s| s.last_used).collect();
            ages.sort_unstable();
            let cutoff = ages[ages.len() / 4];
            self.slots.retain(|_, s| s.last_used > cutoff || matches!(s.state, State::Pending));
        }
    }

    /// The thumbnail for `path` if it is ready; otherwise queues it and returns `None`.
    pub fn get(&mut self, path: &Path, modified: i64, size: u64, ctx: &Context) -> Option<&TextureHandle> {
        let stamp = (modified, size);
        let frame = self.frame;
        let fresh = self.slots.get(path).is_some_and(|s| s.stamp == stamp);
        if !fresh {
            if size > MAX_FILE_BYTES {
                self.slots.insert(path.to_path_buf(), Slot { stamp, state: State::Failed, last_used: frame });
                return None;
            }
            self.slots.insert(path.to_path_buf(), Slot { stamp, state: State::Pending, last_used: frame });
            self.request(path.to_path_buf(), stamp, ctx);
        }
        let slot = self.slots.get_mut(path)?;
        slot.last_used = frame;
        match &slot.state {
            State::Ready(texture) => Some(texture),
            _ => None,
        }
    }

    fn request(&mut self, path: PathBuf, stamp: Stamp, ctx: &Context) {
        if !self.workers_started {
            self.workers_started = true;
            let n = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).saturating_sub(1).clamp(2, 8);
            for i in 0..n {
                let (shared, tx, ctx) = (self.shared.clone(), self.tx.clone(), ctx.clone());
                std::thread::Builder::new().name(format!("thumb{i}")).spawn(move || worker(shared, tx, ctx)).ok();
            }
        }
        let dropped = {
            let mut stack = self.shared.stack.lock().unwrap();
            stack.push(Job { path, stamp });
            if stack.len() > MAX_QUEUED { Some(stack.remove(0)) } else { None }
        };
        // A dropped request is forgotten, so it is asked for again if it comes back into view.
        if let Some(old) = dropped {
            if self.slots.get(&old.path).is_some_and(|s| matches!(s.state, State::Pending) && s.stamp == old.stamp) {
                self.slots.remove(&old.path);
            }
        }
        self.shared.wake.notify_one();
    }
}

fn worker(shared: Arc<Shared>, tx: Sender<(PathBuf, Stamp, Option<TextureHandle>)>, ctx: Context) {
    loop {
        let job = {
            let mut stack = shared.stack.lock().unwrap();
            loop {
                match stack.pop() {
                    Some(job) => break job,
                    None => stack = shared.wake.wait(stack).unwrap(),
                }
            }
        };
        let texture = decode(&job.path)
            .map(|image| ctx.load_texture(job.path.to_string_lossy(), image, TextureOptions::LINEAR));
        if tx.send((job.path, job.stamp, texture)).is_err() {
            return;
        }
        ctx.request_repaint();
    }
}

/// Decodes an image file and scales it down to thumbnail size.
pub fn decode(path: &Path) -> Option<ColorImage> {
    use image::ImageDecoder;

    let mut reader = image::ImageReader::open(path).ok()?.with_guessed_format().ok()?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(1024 * 1024 * 1024);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().ok()?;
    let orientation = decoder.orientation().ok();
    let image = image::DynamicImage::from_decoder(decoder).ok()?;
    let mut small = if image.width() > THUMB_PX || image.height() > THUMB_PX {
        image.thumbnail(THUMB_PX, THUMB_PX)
    } else {
        image
    };
    // Photos are often stored sideways with a rotation note; honour it.
    if let Some(orientation) = orientation {
        small.apply_orientation(orientation);
    }
    let rgba = small.into_rgba8();
    let size = [rgba.width() as usize, rgba.height() as usize];
    Some(ColorImage::from_rgba_unmultiplied(size, rgba.as_raw()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats() {
        assert!(supported("JPG") && supported("png") && supported("webp"));
        assert!(!supported("svg") && !supported("txt") && !supported(""));
    }

    #[test]
    fn decodes_and_scales() {
        let dir = std::env::temp_dir().join(format!("blitz-thumb-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("wide.png");
        image::RgbaImage::from_pixel(1024, 512, image::Rgba([200, 40, 40, 255])).save(&path).unwrap();
        let thumb = decode(&path).expect("decodes");
        assert_eq!(thumb.size, [256, 128]);
        assert_eq!(thumb.pixels[0].r(), 200);

        // Small images are kept as they are, and non-images fail cleanly.
        let tiny = dir.join("tiny.png");
        image::RgbaImage::from_pixel(10, 20, image::Rgba([0, 0, 0, 255])).save(&tiny).unwrap();
        assert_eq!(decode(&tiny).unwrap().size, [10, 20]);
        let fake = dir.join("fake.jpg");
        std::fs::write(&fake, b"not an image").unwrap();
        assert!(decode(&fake).is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
