//! The preview pane's content: a large picture of the selected file (image,
//! video frame, PDF page...), the start of a text file, or a folder summary.
//! Loaded on a worker thread, a moment after the selection settles, so
//! holding an arrow key down never queues up a pile of decodes.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use eframe::egui::{Context, TextureHandle, TextureOptions};

use crate::fsx::Kind;
use crate::thumbs;

/// Longest side of a preview picture, in pixels.
const PREVIEW_PX: u32 = 1024;
/// How much of a text file is shown.
const TEXT_BYTES: usize = 48 * 1024;
/// The selection has to rest this long before loading starts.
const SETTLE: Duration = Duration::from_millis(90);

pub enum Content {
    /// Nothing to show beyond the icon and the details.
    Plain,
    Loading,
    Picture(TextureHandle),
    Text { text: String, truncated: bool },
    Folder { items: usize, more: bool },
}

/// What the pane is asked to show: a file identified by path, time and size.
#[derive(Clone, PartialEq)]
pub struct Subject {
    pub path: PathBuf,
    pub modified: i64,
    pub size: u64,
    pub is_dir: bool,
    pub kind: Kind,
}

pub struct Preview {
    subject: Option<Subject>,
    asked_at: Instant,
    started: bool,
    pub content: Content,
    rx: Option<Receiver<Content>>,
}

impl Preview {
    pub fn new() -> Self {
        Preview { subject: None, asked_at: Instant::now(), started: false, content: Content::Plain, rx: None }
    }

    /// Call every frame with what should be previewed (or `None`).
    pub fn show(&mut self, subject: Option<Subject>, ctx: &Context) {
        if subject != self.subject {
            self.subject = subject;
            self.asked_at = Instant::now();
            self.started = false;
            self.rx = None; // a load for the previous subject is simply ignored
            self.content = if self.subject.is_some() { Content::Loading } else { Content::Plain };
        }
        let Some(subject) = &self.subject else { return };
        if !self.started {
            let waited = self.asked_at.elapsed();
            if waited < SETTLE {
                ctx.request_repaint_after(SETTLE - waited);
                return;
            }
            self.started = true;
            let (tx, rx) = channel();
            self.rx = Some(rx);
            let (subject, ctx) = (subject.clone(), ctx.clone());
            std::thread::Builder::new()
                .name("preview".into())
                .spawn(move || {
                    let content = load(&subject, &ctx);
                    let _ = tx.send(content);
                    ctx.request_repaint();
                })
                .ok();
        }
        if let Some(rx) = &self.rx {
            if let Ok(content) = rx.try_recv() {
                self.content = content;
                self.rx = None;
            }
        }
    }
}

fn load(subject: &Subject, ctx: &Context) -> Content {
    if subject.is_dir {
        return match std::fs::read_dir(&subject.path) {
            Ok(entries) => {
                let limit = 20_000;
                let items = entries.take(limit + 1).count();
                Content::Folder { items: items.min(limit), more: items > limit }
            }
            Err(_) => Content::Plain,
        };
    }
    let ext = subject.path.extension().and_then(|e| e.to_str()).unwrap_or("");
    if thumbs::wanted(subject.kind, ext) {
        thumbs::init_thread();
        if let Some(image) = thumbs::decode_at(&subject.path, PREVIEW_PX) {
            let name = format!("preview:{}", subject.path.to_string_lossy());
            return Content::Picture(ctx.load_texture(name, image, TextureOptions::LINEAR));
        }
    }
    read_text(&subject.path).unwrap_or(Content::Plain)
}

/// The beginning of a file, if it looks like text.
fn read_text(path: &Path) -> Option<Content> {
    use std::io::Read;
    let mut file = std::fs::File::open(path).ok()?;
    let mut bytes = vec![0u8; TEXT_BYTES + 1];
    let mut filled = 0;
    while filled < bytes.len() {
        match file.read(&mut bytes[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(_) => return None,
        }
    }
    let truncated = filled > TEXT_BYTES;
    bytes.truncate(filled.min(TEXT_BYTES));
    if bytes.is_empty() || bytes.contains(&0) {
        return None; // empty, or binary
    }
    // A cut in the middle of a multi-byte character is not a sign of binary data.
    let text = match std::str::from_utf8(&bytes) {
        Ok(t) => t.to_string(),
        Err(e) if e.error_len().is_none() => String::from_utf8_lossy(&bytes[..e.valid_up_to()]).into_owned(),
        Err(_) => return None,
    };
    Some(Content::Text { text: text.trim_start_matches('\u{feff}').to_string(), truncated })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_detection() {
        let dir = std::env::temp_dir().join(format!("blitz-preview-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let text = dir.join("notes.txt");
        std::fs::write(&text, "héllo\nworld").unwrap();
        assert!(matches!(read_text(&text), Some(Content::Text { ref text, truncated: false }) if text == "héllo\nworld"));

        let binary = dir.join("blob.bin");
        std::fs::write(&binary, [0u8, 159, 146, 150, 0, 1]).unwrap();
        assert!(read_text(&binary).is_none());

        let long = dir.join("long.log");
        std::fs::write(&long, "é".repeat(TEXT_BYTES)).unwrap();
        assert!(matches!(read_text(&long), Some(Content::Text { truncated: true, .. })));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
