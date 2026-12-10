//! The preview pane's content: a large picture of the selected file (image,
//! video frame...), a PDF page by page, the start of a text file, or a folder
//! summary. Loaded on a worker thread, a moment after the selection settles,
//! so holding an arrow key down never queues up a pile of decodes.
//!
//! A PDF and a text file can also be searched from the pane. The text of a
//! PDF is read on a worker of its own, the first time a search asks for it,
//! and the pages it is found on arrive while the reading goes on.

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use eframe::egui::{Context, TextureFilter, TextureHandle, TextureOptions};

use crate::fsx::Kind;
use crate::thumbs;

/// Longest side of a preview picture, in pixels.
const PREVIEW_PX: u32 = 1024;
/// Longest side of a document page: enough to read it in a wide pane.
const PAGE_PX: u32 = 1800;
/// How much of a text file is shown.
const TEXT_BYTES: usize = 48 * 1024;
/// The selection has to rest this long before loading starts.
const SETTLE: Duration = Duration::from_millis(90);
/// No search lists more matches than this.
const MAX_HITS: usize = 10_000;

pub enum Content {
    /// Nothing to show beyond the icon and the details.
    Plain,
    Loading,
    Picture(TextureHandle),
    /// One page (counted from 0) of a document that has `pages` of them.
    Page { texture: TextureHandle, page: usize, pages: usize },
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
    /// The page asked for, counted from 0. The one on screen is in `content`
    /// and lags behind for a moment after a turn.
    page: usize,
    /// How many pages the document has, once the first one has been drawn.
    pages: Option<usize>,
    /// A turn of the page is on its way; `Some(true)` if it should show the
    /// end of the page first (paging backwards with the wheel).
    turning: Option<bool>,
    /// Where the page view has to scroll once, right after a turn.
    pub scroll_to: Option<f32>,
    /// Where the page view was scrolled to at the end of the last frame.
    pub page_scroll: f32,
    /// The text in the "go to page" box.
    pub page_text: String,
    pub find: Find,
}

impl Preview {
    pub fn new() -> Self {
        Preview {
            subject: None,
            asked_at: Instant::now(),
            started: false,
            content: Content::Plain,
            rx: None,
            page: 0,
            pages: None,
            turning: None,
            scroll_to: None,
            page_scroll: 0.0,
            page_text: String::new(),
            find: Find::default(),
        }
    }

    /// Call every frame with what should be previewed (or `None`).
    pub fn show(&mut self, subject: Option<Subject>, ctx: &Context) {
        if subject != self.subject {
            self.subject = subject;
            self.asked_at = Instant::now();
            self.started = false;
            self.rx = None; // a load for the previous subject is simply ignored
            self.content = if self.subject.is_some() { Content::Loading } else { Content::Plain };
            self.page = 0;
            self.pages = None;
            self.turning = None;
            self.scroll_to = None;
            self.page_scroll = 0.0;
            self.find = Find::default();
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
        if let Some(content) = self.rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.rx = None;
            let turning = self.turning.take();
            match content {
                Content::Page { page, pages, .. } => {
                    self.page = page;
                    self.pages = Some(pages);
                    if let Some(from_below) = turning {
                        self.scroll_to = Some(if from_below { 1.0e6 } else { 0.0 });
                    }
                    self.content = content;
                }
                // A page that could not be drawn leaves the one on screen.
                _ if turning.is_some() => {
                    if let Content::Page { page, .. } = self.content {
                        self.page = page;
                    }
                }
                other => self.content = other,
            }
        }
        self.find.receive();
    }

    /// The page asked for, counted from 0 (the one on screen follows a moment later).
    pub fn page(&self) -> usize {
        self.page
    }

    /// Turns to another page of the document. `from_below` shows the end of
    /// that page first, for paging backwards with the wheel.
    pub fn turn_to(&mut self, page: usize, from_below: bool, ctx: &Context) {
        let (Some(subject), Some(pages)) = (&self.subject, self.pages) else { return };
        let page = page.min(pages.saturating_sub(1));
        if page == self.page {
            return;
        }
        self.page = page;
        self.turning = Some(from_below);
        let (tx, rx) = channel();
        self.rx = Some(rx); // a turn still on its way is dropped for this one
        let (path, ctx) = (subject.path.clone(), ctx.clone());
        std::thread::Builder::new()
            .name("preview-page".into())
            .spawn(move || {
                thumbs::init_thread();
                let content = pdf_page(&path, page, Some(pages), &ctx).unwrap_or(Content::Plain);
                let _ = tx.send(content);
                ctx.request_repaint();
            })
            .ok();
    }

    /// Call when the text in the search box has changed.
    pub fn find_changed(&mut self, ctx: &Context) {
        self.find.applied = tidy(&self.find.query);
        self.find.current = 0;
        self.find.reveal = true;
        self.find.text_hits.clear();
        self.find.page_hits.clear();
        match &self.content {
            Content::Text { text, .. } => self.find.text_hits = ranges(text, &self.find.applied),
            Content::Page { .. } => {
                if self.find.applied.is_empty() {
                    return;
                }
                if matches!(self.find.reading, Reading::NotAsked) {
                    if let Some(subject) = &self.subject {
                        let (tx, rx) = channel();
                        self.find.reading = Reading::Busy(rx);
                        let (path, ctx) = (subject.path.clone(), ctx.clone());
                        std::thread::Builder::new().name("preview-text".into()).spawn(move || read_pdf_text(&path, &tx, &ctx)).ok();
                    }
                }
                let applied = &self.find.applied;
                self.find.page_hits = self.find.pages.iter().enumerate().filter_map(|(page, text)| hit_on_page(page, text, applied)).collect();
            }
            _ => {}
        }
    }

    /// Goes to the next match, or the previous one: in a text file the match
    /// itself, in a document the next page that has one. Both wrap around.
    pub fn find_step(&mut self, forward: bool, ctx: &Context) {
        if !self.find.text_hits.is_empty() {
            let count = self.find.text_hits.len();
            self.find.current = if forward { (self.find.current + 1) % count } else { (self.find.current + count - 1) % count };
            self.find.reveal = true;
            return;
        }
        let pages: Vec<usize> = self.find.page_hits.iter().map(|(page, _)| *page).collect();
        let target = if forward {
            pages.iter().copied().find(|&page| page > self.page).or(pages.first().copied())
        } else {
            pages.iter().rev().copied().find(|&page| page < self.page).or(pages.last().copied())
        };
        if let Some(page) = target {
            self.turn_to(page, false, ctx);
        }
    }
}

/// Searching inside the previewed file.
#[derive(Default)]
pub struct Find {
    /// What is typed in the search box.
    pub query: String,
    /// The same, tidied (lower case, single spaces): what the hits are for.
    applied: String,
    /// The text of a document, page by page, as far as it has been read.
    pages: Vec<String>,
    reading: Reading,
    /// A document: the pages the text is on, with how often.
    pub page_hits: Vec<(usize, usize)>,
    /// A text file: where the matches are in the text on screen.
    pub text_hits: Vec<Range<usize>>,
    /// Which of `text_hits` is the current one.
    pub current: usize,
    /// The current match has changed and should be scrolled into view.
    pub reveal: bool,
}

/// Where the reading of a document's text stands.
#[derive(Default)]
enum Reading {
    #[default]
    NotAsked,
    Busy(Receiver<TextMsg>),
    Done,
    Failed,
}

enum TextMsg {
    Page(String),
    Done,
    Failed,
}

/// What to tell the user about a search in a document.
pub enum FindNote {
    /// Still reading: this many pages so far.
    Reading(usize),
    /// The file's text cannot be read (damaged, or protected by a password).
    Unreadable,
    /// The pages hold no text at all, as in a scan.
    NoText,
    NotFound,
    Found,
}

impl Find {
    /// The search as it is applied; empty when there is none.
    pub fn applied(&self) -> &str {
        &self.applied
    }

    /// Takes in the pages a reading worker has finished since the last frame.
    fn receive(&mut self) {
        let Reading::Busy(rx) = &self.reading else { return };
        let mut end = None;
        while let Ok(msg) = rx.try_recv() {
            match msg {
                TextMsg::Page(text) => {
                    let page = self.pages.len();
                    self.page_hits.extend(hit_on_page(page, &text, &self.applied));
                    self.pages.push(text);
                }
                TextMsg::Done => end = Some(Reading::Done),
                TextMsg::Failed => end = Some(Reading::Failed),
            }
        }
        if let Some(end) = end {
            self.reading = end;
        }
    }

    /// Where a search in a document stands.
    pub fn note(&self) -> FindNote {
        match &self.reading {
            Reading::Failed => FindNote::Unreadable,
            _ if !self.page_hits.is_empty() => FindNote::Found,
            Reading::Busy(_) | Reading::NotAsked => FindNote::Reading(self.pages.len()),
            Reading::Done if self.pages.iter().all(|text| text.is_empty()) => FindNote::NoText,
            Reading::Done => FindNote::NotFound,
        }
    }

    /// The first match on a page with a little of the text around it, and
    /// how many matches the page has.
    pub fn excerpt(&self, page: usize) -> Option<(String, usize)> {
        let text = self.pages.get(page)?;
        let hits = ranges(text, &self.applied);
        let first = hits.first()?;
        let mut from = first.start.saturating_sub(48);
        while !text.is_char_boundary(from) {
            from -= 1;
        }
        let mut to = (first.end + 72).min(text.len());
        while !text.is_char_boundary(to) {
            to += 1;
        }
        let lead = if from > 0 { "…" } else { "" };
        let tail = if to < text.len() { "…" } else { "" };
        Some((format!("{lead}{}{tail}", &text[from..to]), hits.len()))
    }
}

/// A page and how often the search occurs on it, if it does.
fn hit_on_page(page: usize, text: &str, needle: &str) -> Option<(usize, usize)> {
    let count = ranges(text, needle).len();
    (count > 0).then_some((page, count))
}

/// A search or a page of text with its letters in lower case and every run
/// of spaces and line ends as one space, so that a phrase is found across a
/// line break.
fn tidy(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

/// Where `needle` (already in lower case) occurs in `text`, whatever the
/// case there, as byte ranges of `text`.
pub fn ranges(text: &str, needle: &str) -> Vec<Range<usize>> {
    if needle.is_empty() {
        return Vec::new();
    }
    // Lower case can be longer or shorter than the original, so remember for
    // every byte of the lowered text where its character starts in `text`.
    let mut lowered = String::with_capacity(text.len());
    let mut origin: Vec<u32> = Vec::with_capacity(text.len());
    for (at, ch) in text.char_indices() {
        for low in ch.to_lowercase() {
            let before = lowered.len();
            lowered.push(low);
            origin.extend(std::iter::repeat_n(at as u32, lowered.len() - before));
        }
    }
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(at) = lowered[from..].find(needle) {
        let (start, end) = (from + at, from + at + needle.len());
        let first = origin[start] as usize;
        // The match ends with the whole original character it stops in.
        let last = origin[end - 1] as usize;
        let last_len = text[last..].chars().next().map_or(0, char::len_utf8);
        found.push(first..last + last_len);
        from = end;
        if found.len() >= MAX_HITS {
            break;
        }
    }
    found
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
    thumbs::init_thread();
    if ext.eq_ignore_ascii_case("pdf") {
        if let Some(page) = pdf_page(&subject.path, 0, None, ctx) {
            return page;
        }
    }
    if thumbs::wanted(subject.kind, ext) {
        if let Some(image) = thumbs::decode_at(&subject.path, PREVIEW_PX) {
            let name = format!("preview:{}", subject.path.to_string_lossy());
            return Content::Picture(ctx.load_texture(name, image, TextureOptions::LINEAR));
        }
    }
    read_text(&subject.path).unwrap_or(Content::Plain)
}

/// Draws one page of a PDF. `known` is the number of pages, if an earlier
/// page already told.
fn pdf_page(path: &Path, page: usize, known: Option<usize>, ctx: &Context) -> Option<Content> {
    let (image, counted) = thumbs::pdf_page(path, page, PAGE_PX)?;
    let pages = counted.or(known).or_else(|| pdf_page_count(path)).unwrap_or(page + 1).max(1);
    // A page is usually shown smaller than it was drawn; this keeps small print readable.
    let options = TextureOptions { mipmap_mode: Some(TextureFilter::Linear), ..TextureOptions::LINEAR };
    let texture = ctx.load_texture(format!("preview:{}#{page}", path.to_string_lossy()), image, options);
    Some(Content::Page { texture, page: page.min(pages - 1), pages })
}

/// Opens a PDF for reading its structure and text. `None` if it is damaged
/// or needs a password.
fn open_pdf(path: &Path) -> Option<pdf_extract::Document> {
    // The library gives up on unusual files by panicking; that must not take the worker down.
    std::panic::catch_unwind(|| {
        let mut document = pdf_extract::Document::load(path).ok()?;
        if document.is_encrypted() {
            document.decrypt("").ok()?;
        }
        Some(document)
    })
    .ok()
    .flatten()
}

/// How many pages a PDF has, for systems whose page drawing does not say.
fn pdf_page_count(path: &Path) -> Option<usize> {
    Some(open_pdf(path)?.get_pages().len()).filter(|&pages| pages > 0)
}

/// Reads the text of a PDF and sends it page by page, tidied for searching.
/// A page whose text cannot be read counts as empty. Stops when nobody
/// listens any more.
fn read_pdf_text(path: &Path, tx: &Sender<TextMsg>, ctx: &Context) {
    let Some(document) = open_pdf(path) else {
        let _ = tx.send(TextMsg::Failed);
        ctx.request_repaint();
        return;
    };
    let pages = document.get_pages().len() as u32;
    for number in 1..=pages {
        let text = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut text = String::new();
            let mut output = pdf_extract::PlainTextOutput::new(&mut text);
            let read = pdf_extract::output_doc_page(&document, &mut output, number);
            drop(output);
            if read.is_ok() { text } else { String::new() }
        }))
        .unwrap_or_default();
        if tx.send(TextMsg::Page(tidy_page(&text))).is_err() {
            return;
        }
        if number % 4 == 0 {
            ctx.request_repaint();
        }
    }
    let _ = tx.send(TextMsg::Done);
    ctx.request_repaint();
}

/// A page's text with every run of spaces and line ends as one space (the
/// letters keep their case, for showing an excerpt).
fn tidy_page(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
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

    #[test]
    fn finds_text_whatever_the_case() {
        let text = "Caffè e CAFFÈ, poi caffè.";
        let hits = ranges(text, "caffè");
        assert_eq!(hits.len(), 3);
        assert_eq!(&text[hits[0].clone()], "Caffè");
        assert_eq!(&text[hits[1].clone()], "CAFFÈ");
        assert_eq!(&text[hits[2].clone()], "caffè");

        // Matches do not overlap, an empty search finds nothing, and the
        // ranges stay on character boundaries when lower case changes length.
        assert_eq!(ranges("aaaa", "aa").len(), 2);
        assert!(ranges("anything", "").is_empty());
        let odd = "İstanbul and istanbul";
        for hit in ranges(odd, "stanbul") {
            assert_eq!(&odd[hit], "stanbul");
        }

        // A search is tidied the way a page is, so a phrase is found across a line break.
        assert_eq!(tidy("  Hello \n  World "), "hello world");
        assert_eq!(ranges(&tidy_page("Hello\n   world"), &tidy("hello  WORLD")).len(), 1);
    }

    /// A small PDF: one line of text per page, in a standard font.
    fn tiny_pdf(lines: &[&str]) -> Vec<u8> {
        let mut objects: Vec<String> = Vec::new();
        let kids: Vec<String> = (0..lines.len()).map(|i| format!("{} 0 R", 4 + 2 * i)).collect();
        objects.push("<< /Type /Catalog /Pages 2 0 R >>".into());
        objects.push(format!("<< /Type /Pages /Kids [{}] /Count {} >>", kids.join(" "), lines.len()));
        objects.push("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into());
        for (i, line) in lines.iter().enumerate() {
            let stream = format!("BT /F1 24 Tf 72 720 Td ({line}) Tj ET");
            objects.push(format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Contents {} 0 R /Resources << /Font << /F1 3 0 R >> >> >>",
                5 + 2 * i
            ));
            objects.push(format!("<< /Length {} >>\nstream\n{stream}\nendstream", stream.len()));
        }
        let mut out = String::from("%PDF-1.4\n");
        let mut offsets = Vec::new();
        for (i, object) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.push_str(&format!("{} 0 obj\n{object}\nendobj\n", i + 1));
        }
        let xref = out.len();
        out.push_str(&format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1));
        for offset in offsets {
            out.push_str(&format!("{offset:010} 00000 n \n"));
        }
        out.push_str(&format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objects.len() + 1));
        out.into_bytes()
    }

    #[test]
    fn pdf_pages_and_their_text() {
        let dir = std::env::temp_dir().join(format!("blitz-preview-pdf-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("three.pdf");
        std::fs::write(&path, tiny_pdf(&["Alpha page", "Beta page with a needle", "Gamma page, the Needle again"])).unwrap();
        assert_eq!(pdf_page_count(&path), Some(3));

        let (tx, rx) = channel();
        read_pdf_text(&path, &tx, &Context::default());
        let mut find = Find { applied: tidy("NEEDLE"), reading: Reading::Busy(rx), ..Find::default() };
        find.receive();
        assert_eq!(find.pages.len(), 3);
        assert!(find.pages[0].contains("Alpha"), "{:?}", find.pages);
        assert_eq!(find.page_hits, [(1, 1), (2, 1)]);
        assert!(matches!(find.note(), FindNote::Found));
        let (excerpt, count) = find.excerpt(2).unwrap();
        assert!(excerpt.contains("Needle") && count == 1, "{excerpt}");
        assert!(find.excerpt(0).is_none());

        // Something that is not a PDF is reported, not crashed on.
        let broken = dir.join("broken.pdf");
        std::fs::write(&broken, b"not a pdf at all").unwrap();
        assert_eq!(pdf_page_count(&broken), None);
        let (tx, rx) = channel();
        read_pdf_text(&broken, &tx, &Context::default());
        let mut find = Find { reading: Reading::Busy(rx), ..Find::default() };
        find.receive();
        assert!(matches!(find.note(), FindNote::Unreadable));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
