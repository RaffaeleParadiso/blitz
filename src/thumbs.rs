//! Thumbnails for the icon view. They are produced on a small pool of worker
//! threads and uploaded as textures; the UI only ever asks "is it ready yet?"
//! and draws the generic icon until it is.
//!
//! Common image formats are decoded here. Everything else (videos, audio
//! cover art, PDFs and other documents) is asked of the operating system:
//! the Windows shell's thumbnail providers, or `ffmpeg` / `pdftoppm` on Linux
//! when they are installed.
//!
//! Requests form a stack, so whatever scrolled into view most recently is
//! decoded first and requests that scrolled away long ago are dropped.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex};

use eframe::egui::{ColorImage, Context, TextureHandle, TextureOptions};

use crate::fsx::Kind;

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
    /// For a file-type icon rather than a thumbnail: its cache key and pixel size.
    icon: Option<(String, u32)>,
}

struct Done {
    path: PathBuf,
    stamp: Stamp,
    icon: Option<String>,
    texture: Option<TextureHandle>,
}

struct Shared {
    stack: Mutex<Vec<Job>>,
    wake: Condvar,
}

pub struct Thumbs {
    slots: HashMap<PathBuf, Slot>,
    /// System icons, shared by every file of a type ("s:txt", "l:pdf", or a path for programs).
    icons: HashMap<String, State>,
    shared: Arc<Shared>,
    tx: Sender<Done>,
    rx: Receiver<Done>,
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
            icons: HashMap::new(),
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
        while let Ok(done) = self.rx.try_recv() {
            let state = match done.texture {
                Some(t) => State::Ready(t),
                None => State::Failed,
            };
            if let Some(key) = done.icon {
                self.icons.insert(key, state);
            } else if let Some(slot) = self.slots.get_mut(&done.path) {
                if slot.stamp == done.stamp {
                    slot.state = state;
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
            self.slots.insert(path.to_path_buf(), Slot { stamp, state: State::Pending, last_used: frame });
            self.request(Job { path: path.to_path_buf(), stamp, icon: None }, ctx);
        }
        let slot = self.slots.get_mut(path)?;
        slot.last_used = frame;
        match &slot.state {
            State::Ready(texture) => Some(texture),
            _ => None,
        }
    }

    /// The system icon for a kind of file, if it has been fetched; otherwise
    /// asks for it (once) and returns `None`. Files of one type share an
    /// icon; programs and shortcuts each have their own.
    pub fn icon(&mut self, ext: &str, large: bool, path: impl FnOnce() -> PathBuf, ctx: &Context) -> Option<&TextureHandle> {
        const OWN_ICON: [&str; 8] = ["exe", "lnk", "ico", "url", "msi", "scr", "cur", "appref-ms"];
        let lower = ext.to_ascii_lowercase();
        let mut sample = None;
        let mut path = Some(path);
        let key = if OWN_ICON.contains(&lower.as_str()) {
            let p = (path.take().expect("unused"))();
            let key = format!("{}:{}", if large { 'L' } else { 'S' }, p.to_string_lossy());
            sample = Some(p);
            key
        } else {
            format!("{}:{lower}", if large { 'l' } else { 's' })
        };
        if !self.icons.contains_key(&key) {
            if self.icons.len() > 4000 {
                self.icons.retain(|_, s| matches!(s, State::Pending));
            }
            self.icons.insert(key.clone(), State::Pending);
            let Some(path) = sample.or_else(|| path.take().map(|f| f())) else { return None };
            self.request(Job { path, stamp: (0, 0), icon: Some((key.clone(), if large { 256 } else { 32 })) }, ctx);
        }
        match self.icons.get(&key) {
            Some(State::Ready(texture)) => Some(texture),
            _ => None,
        }
    }

    fn request(&mut self, job: Job, ctx: &Context) {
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
            stack.push(job);
            if stack.len() > MAX_QUEUED { Some(stack.remove(0)) } else { None }
        };
        // A dropped request is forgotten, so it is asked for again if it comes back into view.
        if let Some(old) = dropped {
            if old.icon.is_some() {
                if let Some((key, _)) = &old.icon {
                    self.icons.remove(key);
                }
            } else if self.slots.get(&old.path).is_some_and(|s| matches!(s.state, State::Pending) && s.stamp == old.stamp) {
                self.slots.remove(&old.path);
            }
        }
        self.shared.wake.notify_one();
    }
}

fn worker(shared: Arc<Shared>, tx: Sender<Done>, ctx: Context) {
    system::init_thread();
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
        let image = match &job.icon {
            Some((_, px)) => {
                // The shell's icon cache does not like being asked from many threads at once.
                static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
                let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
                system::icon(&job.path, *px).or_else(|| {
                    std::thread::sleep(std::time::Duration::from_millis(40));
                    system::icon(&job.path, *px)
                })
            }
            None => decode(&job.path),
        };
        let texture = image.map(|image| ctx.load_texture(job.path.to_string_lossy(), image, TextureOptions::LINEAR));
        let done = Done { path: job.path, stamp: job.stamp, icon: job.icon.map(|(key, _)| key), texture };
        if tx.send(done).is_err() {
            return;
        }
        ctx.request_repaint();
    }
}

/// Whether it is worth asking for a thumbnail of this kind of file.
pub fn wanted(kind: Kind, ext: &str) -> bool {
    supported(ext) || system::handles(kind, ext)
}

/// Produces the thumbnail for one file: our own decoder for common image
/// formats, the operating system for everything else.
pub fn decode(path: &Path) -> Option<ColorImage> {
    decode_at(path, THUMB_PX)
}

/// Like [`decode`], at a chosen size (the preview pane asks for a large one).
pub fn decode_at(path: &Path, max: u32) -> Option<ColorImage> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    if supported(ext) { decode_image(path, max) } else { system::thumbnail(path, max) }
}

/// One page of a PDF (counted from 0) as a picture, with the number of pages
/// when the engine that drew it knows. `None` if this system cannot draw PDFs.
pub fn pdf_page(path: &Path, page: usize, max: u32) -> Option<(ColorImage, Option<usize>)> {
    system::pdf_page(path, page, max)
}

/// Prepares a thread of ours for the calls above.
pub fn init_thread() {
    system::init_thread();
}

fn decode_image(path: &Path, max: u32) -> Option<ColorImage> {
    use image::ImageDecoder;

    if std::fs::metadata(path).ok()?.len() > MAX_FILE_BYTES {
        return None;
    }
    let mut reader = image::ImageReader::open(path).ok()?.with_guessed_format().ok()?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(1024 * 1024 * 1024);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().ok()?;
    let orientation = decoder.orientation().ok();
    let image = image::DynamicImage::from_decoder(decoder).ok()?;
    let mut small = shrink(image, max);
    // Photos are often stored sideways with a rotation note; honour it.
    if let Some(orientation) = orientation {
        small.apply_orientation(orientation);
    }
    Some(to_color_image(small))
}

fn shrink(image: image::DynamicImage, max: u32) -> image::DynamicImage {
    if image.width() > max || image.height() > max { image.thumbnail(max, max) } else { image }
}

fn to_color_image(image: image::DynamicImage) -> ColorImage {
    let rgba = image.into_rgba8();
    let size = [rgba.width() as usize, rgba.height() as usize];
    ColorImage::from_rgba_unmultiplied(size, rgba.as_raw())
}

/// Thumbnails from the Windows shell: whatever Explorer itself can preview
/// (videos, album art, and documents that have a thumbnail provider installed).
#[cfg(windows)]
mod system {
    use super::*;

    pub fn init_thread() {
        use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx};
        // SAFETY: plain per-thread COM initialisation; the thread lives for the whole run.
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        }
    }

    pub fn handles(kind: Kind, _ext: &str) -> bool {
        matches!(kind, Kind::Image | Kind::Video | Kind::Audio | Kind::Doc)
    }

    pub fn icon(path: &Path, px: u32) -> Option<ColorImage> {
        shell_image(path, px, true)
    }

    pub fn thumbnail(path: &Path, max: u32) -> Option<ColorImage> {
        if let Some(image) = shell_image(path, max, false) {
            return Some(image);
        }
        // No thumbnail provider for PDFs is installed on most machines, but
        // Windows ships a PDF engine: render the first page with it.
        let is_pdf = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("pdf"));
        if is_pdf { pdf_page(path, 0, max).map(|(image, _)| image) } else { None }
    }

    /// Renders one page of a PDF with the system's own PDF engine. A page past
    /// the end gives the last one.
    pub fn pdf_page(path: &Path, page: usize, max: u32) -> Option<(ColorImage, Option<usize>)> {
        use windows::Data::Pdf::{PdfDocument, PdfPageRenderOptions};
        use windows::Storage::StorageFile;
        use windows::Storage::Streams::{DataReader, InMemoryRandomAccessStream};
        use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
        use windows::core::HSTRING;

        let path = path.to_path_buf();
        // These calls block until done, which they may only do on a
        // multithreaded-apartment thread; the thumbnail workers are not one.
        let render = move || -> Option<(Vec<u8>, usize)> {
            // SAFETY: plain per-thread COM initialisation on a thread of our own.
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            }
            let file = StorageFile::GetFileFromPathAsync(&HSTRING::from(path.as_os_str())).ok()?.join().ok()?;
            let document = PdfDocument::LoadFromFileAsync(&file).ok()?.join().ok()?;
            let count = document.PageCount().ok()?.max(1);
            let page = document.GetPage((page as u32).min(count - 1)).ok()?;
            let size = page.Size().ok()?;
            let scale = max as f32 / size.Width.max(size.Height).max(1.0);
            let options = PdfPageRenderOptions::new().ok()?;
            options.SetDestinationWidth((size.Width * scale).round().max(1.0) as u32).ok()?;
            options.SetDestinationHeight((size.Height * scale).round().max(1.0) as u32).ok()?;
            let stream = InMemoryRandomAccessStream::new().ok()?;
            page.RenderWithOptionsToStreamAsync(&stream, &options).ok()?.join().ok()?;
            let len = u32::try_from(stream.Size().ok()?).ok()?;
            let reader = DataReader::CreateDataReader(&stream.GetInputStreamAt(0).ok()?).ok()?;
            reader.LoadAsync(len).ok()?.join().ok()?;
            let mut bytes = vec![0u8; len as usize];
            reader.ReadBytes(&mut bytes).ok()?;
            Some((bytes, count as usize))
        };
        let (bytes, count) = std::thread::spawn(render).join().ok()??;
        let image = image::load_from_memory(&bytes).ok()?;
        Some((to_color_image(shrink(image, max)), Some(count)))
    }

    fn shell_image(path: &Path, max: u32, icon_only: bool) -> Option<ColorImage> {
        use std::ffi::c_void;
        use windows::Win32::Foundation::SIZE;
        use windows::Win32::Graphics::Gdi::{
            BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject, GetDC, GetDIBits, GetObjectW,
            HGDIOBJ, ReleaseDC,
        };
        use windows::Win32::System::Com::IBindCtx;
        use windows::Win32::UI::Shell::{IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_ICONONLY, SIIGBF_THUMBNAILONLY};
        use windows::core::HSTRING;

        // SAFETY: the bitmap handle is owned by us and deleted before returning;
        // the pixel buffer passed to GetDIBits is exactly width * height * 4 bytes.
        unsafe {
            let factory: IShellItemImageFactory =
                SHCreateItemFromParsingName(&HSTRING::from(path.as_os_str()), None::<&IBindCtx>).ok()?;
            let side = max as i32;
            // THUMBNAILONLY: fail rather than hand back the file-type icon.
            let bitmap = factory.GetImage(SIZE { cx: side, cy: side }, if icon_only { SIIGBF_ICONONLY } else { SIIGBF_THUMBNAILONLY }).ok()?;
            let handle = HGDIOBJ(bitmap.0);

            let mut info = BITMAP::default();
            let got = GetObjectW(handle, size_of::<BITMAP>() as i32, Some(&mut info as *mut _ as *mut c_void));
            let (w, h) = (info.bmWidth, info.bmHeight.abs());
            if got == 0 || w <= 0 || h <= 0 || w > 4096 || h > 4096 {
                let _ = DeleteObject(handle);
                return None;
            }
            let mut pixels = vec![0u8; w as usize * h as usize * 4];
            let mut format = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h, // top-down rows
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let dc = GetDC(None);
            let rows = GetDIBits(dc, bitmap, 0, h as u32, Some(pixels.as_mut_ptr() as *mut c_void), &mut format, DIB_RGB_COLORS);
            ReleaseDC(None, dc);
            let _ = DeleteObject(handle);
            if rows == 0 {
                return None;
            }
            // BGRA to RGBA. Bitmaps without an alpha channel report alpha 0 everywhere.
            let no_alpha = pixels.chunks_exact(4).all(|px| px[3] == 0);
            for px in pixels.chunks_exact_mut(4) {
                px.swap(0, 2);
                if no_alpha {
                    px[3] = 255;
                }
            }
            Some(ColorImage::from_rgba_premultiplied([w as usize, h as usize], &pixels))
        }
    }
}

/// Thumbnails from command-line tools, when they are installed:
/// `ffmpeg` for a video frame or album art, `pdftoppm` for a PDF's first page.
#[cfg(not(windows))]
mod system {
    use super::*;
    use std::process::{Command, Stdio};
    use std::sync::OnceLock;
    use std::time::Duration;

    pub fn init_thread() {}

    /// Looks `name` up on the PATH once.
    fn tool(name: &'static str) -> Option<&'static PathBuf> {
        static FFMPEG: OnceLock<Option<PathBuf>> = OnceLock::new();
        static PDFTOPPM: OnceLock<Option<PathBuf>> = OnceLock::new();
        let slot = if name == "ffmpeg" { &FFMPEG } else { &PDFTOPPM };
        slot.get_or_init(|| {
            let path = std::env::var_os("PATH")?;
            std::env::split_paths(&path).map(|dir| dir.join(name)).find(|p| p.is_file())
        })
        .as_ref()
    }

    pub fn handles(kind: Kind, ext: &str) -> bool {
        match kind {
            Kind::Video | Kind::Audio => tool("ffmpeg").is_some(),
            Kind::Doc => ext.eq_ignore_ascii_case("pdf") && tool("pdftoppm").is_some(),
            _ => false,
        }
    }

    /// Runs a tool that writes an image to its standard output, giving up
    /// (and killing it) if it takes too long.
    fn capture(mut cmd: Command) -> Option<Vec<u8>> {
        use std::io::Read;
        let mut child = cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
        let mut out = child.stdout.take()?;
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = out.read_to_end(&mut bytes);
            let _ = tx.send(bytes);
        });
        let bytes = rx.recv_timeout(Duration::from_secs(12)).ok();
        if bytes.is_none() {
            let _ = child.kill();
        }
        let _ = child.wait();
        bytes.filter(|b| !b.is_empty())
    }

    /// The icon the desktop's icon theme has for this kind of file.
    pub fn icon(path: &Path, px: u32) -> Option<ColorImage> {
        let name = path.file_name()?.to_string_lossy();
        let file = crate::platform::desktop().icon_file(&name, px)?;
        crate::xdg::draw_icon(&file, px)
    }

    /// Renders one page of a PDF with `pdftoppm`, which does not say how many
    /// pages there are. A page past the end gives nothing.
    pub fn pdf_page(path: &Path, page: usize, max: u32) -> Option<(ColorImage, Option<usize>)> {
        let number = (page + 1).to_string();
        let mut cmd = Command::new(tool("pdftoppm")?);
        cmd.args(["-png", "-f", &number, "-l", &number, "-scale-to", &max.to_string()]).arg(path);
        let image = image::load_from_memory(&capture(cmd)?).ok()?;
        Some((to_color_image(shrink(image, max)), None))
    }

    pub fn thumbnail(path: &Path, max: u32) -> Option<ColorImage> {
        let side = max.to_string();
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        if ext.eq_ignore_ascii_case("pdf") {
            return pdf_page(path, 0, max).map(|(image, _)| image);
        }
        let bytes = {
            let ffmpeg = tool("ffmpeg")?;
            // A frame a moment in (the very first one is often black); for
            // short clips and audio files, whatever picture comes first.
            let frame = |seek: Option<&str>| {
                let mut cmd = Command::new(ffmpeg);
                cmd.args(["-v", "error", "-nostdin"]);
                if let Some(at) = seek {
                    cmd.args(["-ss", at]);
                }
                cmd.arg("-i").arg(path);
                cmd.args(["-frames:v", "1", "-vf"]).arg(format!("scale={side}:{side}:force_original_aspect_ratio=decrease"));
                cmd.args(["-f", "image2pipe", "-vcodec", "png", "pipe:1"]);
                capture(cmd)
            };
            frame(Some("1")).or_else(|| frame(None))?
        };
        let image = image::load_from_memory(&bytes).ok()?;
        Some(to_color_image(shrink(image, max)))
    }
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

