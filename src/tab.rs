//! One browsing tab: the listing currently shown, how it is sorted and
//! filtered, the selection, and navigation history. No drawing in here.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::mpsc::TryRecvError;
use std::time::{Duration, Instant};

use eframe::egui::Context;

use crate::fsx::{self, Entry, SortKey};
use crate::index::Index;
use crate::loader::{self, Load, Msg};
use crate::platform;

/// Listings of recently visited folders, so Back / Up / revisits paint
/// instantly from memory while a fresh listing loads behind them.
#[derive(Default)]
pub struct DirCache {
    map: HashMap<PathBuf, Vec<Entry>>,
    order: VecDeque<PathBuf>,
    total: usize,
}

impl DirCache {
    const MAX_DIRS: usize = 48;
    const MAX_ENTRIES: usize = 1_500_000;

    pub fn put(&mut self, path: PathBuf, entries: Vec<Entry>) {
        if entries.is_empty() || entries.len() > Self::MAX_ENTRIES / 2 {
            return;
        }
        if let Some(old) = self.map.remove(&path) {
            self.total -= old.len();
            self.order.retain(|p| p != &path);
        }
        self.total += entries.len();
        self.map.insert(path.clone(), entries);
        self.order.push_back(path);
        while self.order.len() > Self::MAX_DIRS || self.total > Self::MAX_ENTRIES {
            let Some(victim) = self.order.pop_front() else { break };
            if let Some(v) = self.map.remove(&victim) {
                self.total -= v.len();
            }
        }
    }

    pub fn take(&mut self, path: &Path) -> Option<Vec<Entry>> {
        let v = self.map.remove(path)?;
        self.total -= v.len();
        self.order.retain(|p| p != path);
        Some(v)
    }
}

struct Hist {
    path: PathBuf,
    scroll: f32,
}

pub struct Rename {
    /// Name being edited (relative name as stored in the entry).
    pub original: String,
    pub text: String,
    pub just_started: bool,
}

pub struct Tab {
    pub id: u64,
    /// Current folder. Empty means the virtual drive list ("This PC").
    pub path: PathBuf,
    pub entries: Vec<Entry>,
    /// Indices into `entries` that pass the hidden-file and text filters, in display order.
    pub view: Vec<u32>,

    load: Option<Load>,
    /// While true, incoming chunks go to `pending` and replace `entries` in
    /// one step when the load finishes (flicker-free refresh).
    swap: bool,
    pending: Vec<Entry>,
    stash: Option<Vec<Entry>>,
    pub loading: bool,
    pub load_started: Instant,
    pub load_time: Option<Duration>,
    pub error: Option<String>,
    pub truncated: bool,

    history: Vec<Hist>,
    hist_pos: usize,

    pub sort: SortKey,
    pub asc: bool,
    /// Text in the search box. Filters the current folder as you type.
    pub filter: String,
    /// `Some(query)` while the list shows recursive search results.
    pub search: Option<String>,
    search_hidden: bool,
    /// The current search looks inside files rather than at names.
    pub search_inside: bool,
    /// Set while the search box searches the whole computer through the index
    /// rather than this folder. Results then carry full paths as their names.
    pub everywhere: Option<Index>,
    /// Set while this tab shows the inside of an archive: the archive file and
    /// the folder inside it. Everything in such a tab is read-only.
    pub archive: Option<(PathBuf, String)>,
    /// Set while this tab shows a folder on a server (see `remote`).
    pub remote: bool,

    /// Keyboard cursor and range-selection anchor, as indices into `view`.
    pub focus: Option<usize>,
    pub anchor: Option<usize>,
    pub sel_count: usize,
    pub sel_size: u64,

    /// One-shot requests consumed by the list widget.
    pub reveal_row: Option<usize>,
    pub set_scroll: Option<f32>,
    /// Last scroll offset reported by the list widget.
    pub scroll_offset: f32,

    pub rename: Option<Rename>,
    select_after_load: Vec<String>,
    rename_after_load: bool,

    typeahead: String,
    typeahead_at: Instant,
}

impl Tab {
    pub fn new(id: u64, path: PathBuf, sort: (SortKey, bool), cache: &mut DirCache, ctx: &Context) -> Self {
        let mut tab = Tab {
            id,
            path: PathBuf::new(),
            entries: Vec::new(),
            view: Vec::new(),
            load: None,
            swap: false,
            pending: Vec::new(),
            stash: None,
            loading: false,
            load_started: Instant::now(),
            load_time: None,
            error: None,
            truncated: false,
            history: vec![Hist { path: path.clone(), scroll: 0.0 }],
            hist_pos: 0,
            sort: sort.0,
            asc: sort.1,
            filter: String::new(),
            search: None,
            search_hidden: false,
            search_inside: false,
            everywhere: None,
            archive: None,
            remote: false,
            focus: None,
            anchor: None,
            sel_count: 0,
            sel_size: 0,
            reveal_row: None,
            set_scroll: None,
            scroll_offset: 0.0,
            rename: None,
            select_after_load: Vec::new(),
            rename_after_load: false,
            typeahead: String::new(),
            typeahead_at: Instant::now(),
        };
        tab.go(path, 0.0, cache, ctx, true);
        tab
    }

    pub fn title(&self) -> String {
        platform::display_name(&self.path)
    }

    // ------------------------------ navigation ------------------------------

    pub fn navigate(&mut self, path: PathBuf, cache: &mut DirCache, ctx: &Context, show_hidden: bool) {
        if path == self.path && self.search.is_none() {
            self.refresh(ctx);
            return;
        }
        self.history[self.hist_pos].scroll = self.scroll_offset;
        self.history.truncate(self.hist_pos + 1);
        self.history.push(Hist { path: path.clone(), scroll: 0.0 });
        self.hist_pos += 1;
        self.go(path, 0.0, cache, ctx, show_hidden);
    }

    pub fn can_back(&self) -> bool {
        self.hist_pos > 0
    }

    pub fn can_forward(&self) -> bool {
        self.hist_pos + 1 < self.history.len()
    }

    pub fn can_up(&self) -> bool {
        platform::parent_of(&self.path).is_some()
    }

    pub fn back(&mut self, cache: &mut DirCache, ctx: &Context, show_hidden: bool) {
        if self.can_back() {
            self.step_history(self.hist_pos - 1, cache, ctx, show_hidden);
        }
    }

    pub fn forward(&mut self, cache: &mut DirCache, ctx: &Context, show_hidden: bool) {
        if self.can_forward() {
            self.step_history(self.hist_pos + 1, cache, ctx, show_hidden);
        }
    }

    fn step_history(&mut self, to: usize, cache: &mut DirCache, ctx: &Context, show_hidden: bool) {
        self.history[self.hist_pos].scroll = self.scroll_offset;
        self.hist_pos = to;
        let (path, scroll) = (self.history[to].path.clone(), self.history[to].scroll);
        self.go(path, scroll, cache, ctx, show_hidden);
    }

    pub fn up(&mut self, cache: &mut DirCache, ctx: &Context, show_hidden: bool) {
        if let Some(parent) = platform::parent_of(&self.path) {
            self.navigate(parent, cache, ctx, show_hidden);
        }
    }

    /// Switches to `path`: shows a cached listing immediately when there is
    /// one, and always starts a fresh load.
    fn go(&mut self, path: PathBuf, scroll: f32, cache: &mut DirCache, ctx: &Context, show_hidden: bool) {
        self.park(cache);

        // Coming back up to a parent: put the cursor on the folder we left.
        self.select_after_load.clear();
        self.rename_after_load = false;
        let came_from_child = platform::parent_of(&self.path).as_deref() == Some(path.as_path());
        if came_from_child && !self.path.as_os_str().is_empty() {
            let child = match self.path.file_name() {
                Some(n) => n.to_string_lossy().into_owned(),
                None => self.path.to_string_lossy().into_owned(), // a drive root, listed as "C:\"
            };
            self.select_after_load.push(child);
        }

        self.remote = crate::remote::is_remote(&path);
        self.archive = if self.remote { None } else { crate::arcview::locate(&path) };
        self.path = path;
        self.filter.clear();
        self.search = None;
        self.everywhere = None;
        self.rename = None;
        self.error = None;
        self.truncated = false;
        self.focus = None;
        self.anchor = None;
        self.typeahead.clear();
        self.pending.clear();
        self.loading = true;
        self.load_started = Instant::now();

        match cache.take(&self.path) {
            Some(mut cached) => {
                for e in &mut cached {
                    e.selected = false;
                }
                fsx::sort_entries(&mut cached, self.sort, self.asc);
                self.entries = cached;
                self.swap = true;
            }
            None => {
                self.entries = Vec::new();
                self.swap = false;
            }
        }
        self.rebuild_view(show_hidden);
        if self.swap {
            self.apply_pending_selection();
        }
        self.set_scroll = Some(scroll);
        self.scroll_offset = scroll;
        self.load = Some(loader::list(self.path.clone(), ctx.clone()));
    }

    /// Hands the current listing to the cache before leaving the folder.
    fn park(&mut self, cache: &mut DirCache) {
        let complete = self.error.is_none() && (!self.loading || self.swap);
        let entries = match self.stash.take() {
            Some(stashed) => stashed, // we were showing search results; park the real listing
            None if self.search.is_none() && complete => std::mem::take(&mut self.entries),
            None => return,
        };
        cache.put(self.path.clone(), entries);
    }

    /// Reloads the current folder (or re-runs the search) without flicker.
    pub fn refresh(&mut self, ctx: &Context) {
        if let Some(q) = self.search.clone() {
            self.run_search(q, ctx, self.search_hidden, self.search_inside);
            return;
        }
        self.swap = !self.entries.is_empty() && self.error.is_none();
        self.pending.clear();
        self.loading = true;
        self.load_started = Instant::now();
        self.load = Some(loader::list(self.path.clone(), ctx.clone()));
    }

    /// After the next (re)load, select these names; optionally start renaming the first.
    pub fn select_when_loaded(&mut self, names: Vec<String>, rename: bool) {
        self.select_after_load = names;
        self.rename_after_load = rename;
    }

    // -------------------------------- search --------------------------------

    /// Searches the current folder and everything below it for the filter text.
    pub fn start_search(&mut self, ctx: &Context, show_hidden: bool, inside_files: bool) {
        let query = self.filter.trim().to_string();
        let in_archive = (self.archive.is_some() || self.remote) && self.everywhere.is_none();
        if query.is_empty() || in_archive || (self.path.as_os_str().is_empty() && self.everywhere.is_none()) {
            return;
        }
        if self.search.is_none() && self.stash.is_none() && !self.loading && self.error.is_none() {
            self.stash = Some(std::mem::take(&mut self.entries));
        }
        self.run_search(query, ctx, show_hidden, inside_files);
    }

    fn run_search(&mut self, query: String, ctx: &Context, show_hidden: bool, inside_files: bool) {
        self.search_inside = inside_files && self.everywhere.is_none();
        self.search_hidden = show_hidden;
        self.entries = Vec::new();
        self.view.clear();
        self.pending.clear();
        self.swap = false;
        self.focus = None;
        self.anchor = None;
        self.rename = None;
        self.error = None;
        self.truncated = false;
        self.recount();
        self.set_scroll = Some(0.0);
        self.loading = true;
        self.load_started = Instant::now();
        // Hidden folders are only descended into when hidden files are shown.
        self.load = Some(match &self.everywhere {
            Some(index) => loader::search_index(index.clone(), query.clone(), show_hidden, ctx.clone()),
            None => loader::search(self.path.clone(), query.clone(), show_hidden, inside_files, ctx.clone()),
        });
        self.search = Some(query);
    }

    /// Leaves search mode and shows the folder again.
    pub fn end_search(&mut self, ctx: &Context, show_hidden: bool) {
        if self.search.take().is_none() {
            return;
        }
        self.load = None;
        self.loading = false;
        self.truncated = false;
        self.focus = None;
        self.anchor = None;
        self.entries = self.stash.take().unwrap_or_default();
        for e in &mut self.entries {
            e.selected = false;
        }
        fsx::sort_entries(&mut self.entries, self.sort, self.asc);
        self.rebuild_view(show_hidden);
        self.set_scroll = Some(0.0);
        self.refresh(ctx);
    }

    // ------------------------------- loading --------------------------------

    /// Drains whatever the worker has produced. Returns true if anything changed.
    pub fn poll(&mut self, show_hidden: bool) -> bool {
        let Some(load) = &self.load else { return false };
        let mut changed = false;
        let mut done = None;
        loop {
            match load.rx.try_recv() {
                Ok(Msg::Chunk(mut chunk)) => {
                    if self.swap {
                        self.pending.append(&mut chunk);
                    } else {
                        self.entries.append(&mut chunk);
                    }
                    changed = true;
                }
                Ok(Msg::Done { error, elapsed, truncated }) => {
                    done = Some((error, elapsed, truncated));
                    break;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    done = Some((Some("The loader stopped unexpectedly.".to_string()), Duration::ZERO, false));
                    break;
                }
            }
        }

        if let Some((error, elapsed, truncated)) = done {
            self.load = None;
            self.loading = false;
            self.load_time = Some(elapsed);
            self.truncated = truncated;
            let focus_name = self.focus_name();
            if self.swap {
                self.swap = false;
                let selected: HashSet<Box<str>> =
                    self.entries.iter().filter(|e| e.selected).map(|e| e.name.clone()).collect();
                self.entries = std::mem::take(&mut self.pending);
                if !selected.is_empty() {
                    for e in &mut self.entries {
                        e.selected = selected.contains(&e.name);
                    }
                }
            }
            self.error = error;
            fsx::sort_entries(&mut self.entries, self.sort, self.asc);
            self.rebuild_view(show_hidden);
            self.restore_focus(focus_name);
            self.apply_pending_selection();
            return true;
        }
        if changed && !self.swap {
            // Still streaming: show what has arrived so far, in arrival order.
            self.rebuild_view(show_hidden);
        }
        changed
    }

    fn apply_pending_selection(&mut self) {
        if self.select_after_load.is_empty() || (self.loading && !self.swap) {
            return;
        }
        let names: HashSet<String> = self.select_after_load.iter().cloned().collect();
        let mut first = None;
        let mut any = false;
        for (vi, &ei) in self.view.iter().enumerate() {
            if names.contains(&*self.entries[ei as usize].name) {
                any = true;
                first.get_or_insert(vi);
            }
        }
        if !any {
            if !self.loading {
                self.select_after_load.clear();
                self.rename_after_load = false;
            }
            return;
        }
        for e in &mut self.entries {
            e.selected = false;
        }
        for &ei in &self.view {
            let e = &mut self.entries[ei as usize];
            if names.contains(&*e.name) {
                e.selected = true;
            }
        }
        self.focus = first;
        self.anchor = first;
        self.reveal_row = first;
        self.recount();
        self.select_after_load.clear();
        if std::mem::take(&mut self.rename_after_load) {
            self.begin_rename();
        }
    }

    // ---------------------------- view and sorting ---------------------------

    /// Recomputes `view` from `entries`. Anything that drops out of view is
    /// deselected, so no action can ever touch a file the user cannot see.
    pub fn rebuild_view(&mut self, show_hidden: bool) {
        // The search box may hold filters such as "size:>1mb" besides a name.
        let query = fsx::Query::parse(if self.search.is_some() { "" } else { &self.filter });
        let unfiltered = query.is_empty();
        self.view.clear();
        self.view.reserve(self.entries.len());
        for (i, e) in self.entries.iter_mut().enumerate() {
            if (show_hidden || !e.is_hidden()) && (unfiltered || query.matches(e)) {
                self.view.push(i as u32);
            } else {
                e.selected = false;
            }
        }
        if self.focus.is_some_and(|f| f >= self.view.len()) {
            self.focus = None;
        }
        if self.anchor.is_some_and(|a| a >= self.view.len()) {
            self.anchor = None;
        }
        self.recount();
    }

    /// Stores a folder's total size in its row (worked out in the background).
    pub fn set_dir_size(&mut self, name: &str, size: u64, show_hidden: bool) {
        let Some(e) = self.entries.iter_mut().find(|e| e.is_dir() && &*e.name == name) else { return };
        e.size = size;
        e.flags |= fsx::F_SIZED;
        if self.sort == SortKey::Size {
            // The order depends on sizes: keep it right as they come in.
            let focus_name = self.focus_name();
            fsx::sort_entries(&mut self.entries, self.sort, self.asc);
            self.rebuild_view(show_hidden);
            self.restore_focus(focus_name);
        } else {
            self.recount();
        }
    }

    /// Writes folder sizes that were worked out earlier into their rows
    /// (`sized`: index of the entry, size). In a list ordered by size the rows
    /// then move to where they belong; `known` is asked about the folders that
    /// are not on screen, so that the order settles at once instead of screen
    /// by screen. True if rows may have moved.
    pub fn set_known_sizes(&mut self, sized: &[(usize, u64)], show_hidden: bool, known: &mut dyn FnMut(&Path, i64) -> Option<u64>) -> bool {
        for &(index, size) in sized {
            if let Some(e) = self.entries.get_mut(index) {
                e.size = size;
                e.flags |= fsx::F_SIZED;
            }
        }
        if sized.is_empty() || self.sort != SortKey::Size {
            return false;
        }
        for e in &mut self.entries {
            if e.is_dir() && e.flags & (fsx::F_SIZED | fsx::F_DRIVE) == 0 {
                if let Some(size) = known(&fsx::entry_path(&self.path, e), e.modified) {
                    e.size = size;
                    e.flags |= fsx::F_SIZED;
                }
            }
        }
        let focus_name = self.focus_name();
        fsx::sort_entries(&mut self.entries, self.sort, self.asc);
        self.rebuild_view(show_hidden);
        self.restore_focus(focus_name);
        true
    }

    pub fn set_sort(&mut self, key: SortKey, show_hidden: bool) {
        if self.sort == key {
            self.asc = !self.asc;
        } else {
            self.sort = key;
            // Names read best A-Z; dates and sizes are most useful biggest/newest first.
            self.asc = matches!(key, SortKey::Name | SortKey::Type);
        }
        let focus_name = self.focus_name();
        fsx::sort_entries(&mut self.entries, self.sort, self.asc);
        self.rebuild_view(show_hidden);
        self.restore_focus(focus_name);
    }

    /// Call after the filter text or the hidden-files setting changed.
    pub fn refilter(&mut self, show_hidden: bool) {
        let focus_name = self.focus_name();
        self.rebuild_view(show_hidden);
        self.restore_focus(focus_name);
        if self.focus.is_none() {
            self.set_scroll = Some(0.0);
        }
    }

    fn focus_name(&self) -> Option<Box<str>> {
        self.focus.and_then(|f| self.view.get(f)).map(|&ei| self.entries[ei as usize].name.clone())
    }

    fn restore_focus(&mut self, name: Option<Box<str>>) {
        self.focus = name.and_then(|n| self.view.iter().position(|&ei| self.entries[ei as usize].name == n));
        self.anchor = self.focus;
    }

    // ------------------------------- selection ------------------------------

    pub fn entry(&self, view_index: usize) -> &Entry {
        &self.entries[self.view[view_index] as usize]
    }

    pub fn entry_path(&self, view_index: usize) -> PathBuf {
        fsx::entry_path(&self.path, self.entry(view_index))
    }

    pub fn recount(&mut self) {
        let (mut n, mut size) = (0, 0);
        for &ei in &self.view {
            let e = &self.entries[ei as usize];
            if e.selected {
                n += 1;
                size += e.size;
            }
        }
        self.sel_count = n;
        self.sel_size = size;
    }

    pub fn clear_selection(&mut self) {
        if self.sel_count > 0 {
            for e in &mut self.entries {
                e.selected = false;
            }
        }
        self.sel_count = 0;
        self.sel_size = 0;
    }

    pub fn select_only(&mut self, vi: usize) {
        self.clear_selection();
        let ei = self.view[vi] as usize;
        self.entries[ei].selected = true;
        self.focus = Some(vi);
        self.anchor = Some(vi);
        self.recount();
    }

    pub fn toggle(&mut self, vi: usize) {
        let ei = self.view[vi] as usize;
        self.entries[ei].selected ^= true;
        self.focus = Some(vi);
        self.anchor = Some(vi);
        self.recount();
    }

    /// Selects everything between the anchor and `vi` (Shift+click / Shift+arrows).
    pub fn select_range_to(&mut self, vi: usize, additive: bool) {
        let anchor = self.anchor.unwrap_or(vi).min(self.view.len().saturating_sub(1));
        if !additive {
            self.clear_selection();
        }
        let (lo, hi) = (anchor.min(vi), anchor.max(vi));
        for i in lo..=hi {
            let ei = self.view[i] as usize;
            self.entries[ei].selected = true;
        }
        self.focus = Some(vi);
        self.anchor = Some(anchor);
        self.recount();
    }

    /// Replaces the selection with the rows `lo..=hi` (rubber-band drag).
    pub fn select_span(&mut self, lo: usize, hi: usize, additive: bool) {
        if !additive {
            self.clear_selection();
        }
        if !self.view.is_empty() && lo < self.view.len() {
            for i in lo..=hi.min(self.view.len() - 1) {
                let ei = self.view[i] as usize;
                self.entries[ei].selected = true;
            }
        }
        self.recount();
    }

    /// Replaces the selection with the given view rows (box selection in the icon view).
    pub fn select_indices(&mut self, rows: impl Iterator<Item = usize>, additive: bool) {
        if !additive {
            self.clear_selection();
        }
        for vi in rows {
            if let Some(&ei) = self.view.get(vi) {
                self.entries[ei as usize].selected = true;
            }
        }
        self.recount();
    }

    pub fn select_all(&mut self) {
        for &ei in &self.view {
            self.entries[ei as usize].selected = true;
        }
        self.recount();
    }

    pub fn selected_paths(&self) -> Vec<PathBuf> {
        self.view
            .iter()
            .map(|&ei| &self.entries[ei as usize])
            .filter(|e| e.selected)
            .map(|e| fsx::entry_path(&self.path, e))
            .collect()
    }

    /// View index of the single selected row, if exactly one is selected.
    pub fn single_selected(&self) -> Option<usize> {
        if self.sel_count != 1 {
            return None;
        }
        self.view.iter().position(|&ei| self.entries[ei as usize].selected)
    }

    /// Moves the keyboard cursor to `vi` with the usual modifier semantics.
    pub fn move_focus(&mut self, vi: usize, shift: bool, ctrl: bool) {
        if self.view.is_empty() {
            return;
        }
        let vi = vi.min(self.view.len() - 1);
        if shift {
            self.select_range_to(vi, false);
        } else if ctrl {
            self.focus = Some(vi);
        } else {
            self.select_only(vi);
        }
        self.reveal_row = Some(vi);
    }

    /// Type-to-jump: focus the next item whose name starts with what was typed.
    /// True while a type-to-jump word is being typed (so Space belongs to it).
    pub fn typing_ahead(&self) -> bool {
        !self.typeahead.is_empty() && self.typeahead_at.elapsed() < Duration::from_millis(900)
    }

    pub fn type_ahead(&mut self, text: &str) {
        if self.view.is_empty() {
            return;
        }
        if self.typeahead_at.elapsed() > Duration::from_millis(900) {
            self.typeahead.clear();
        }
        self.typeahead_at = Instant::now();
        if self.typeahead.is_empty() && text.trim().is_empty() {
            return;
        }
        self.typeahead.push_str(&text.to_lowercase());

        // Pressing one letter repeatedly cycles through the matches.
        let mut chars = self.typeahead.chars();
        let first = chars.next().unwrap_or(' ');
        let cycling = self.typeahead.chars().count() > 1 && chars.all(|c| c == first);
        let needle: String = if cycling { first.to_string() } else { self.typeahead.clone() };
        let single = needle.chars().count() == 1;

        let n = self.view.len();
        let start = match self.focus {
            Some(f) if single => (f + 1) % n,
            Some(f) => f,
            None => 0,
        };
        for k in 0..n {
            let vi = (start + k) % n;
            let name = self.entry(vi).fname();
            let hit = match name.get(..needle.len()) {
                Some(prefix) if name.is_ascii() => prefix.eq_ignore_ascii_case(&needle),
                _ => name.to_lowercase().starts_with(&needle),
            };
            if hit {
                self.select_only(vi);
                self.reveal_row = Some(vi);
                return;
            }
        }
    }

    // -------------------------------- rename --------------------------------

    pub fn begin_rename(&mut self) {
        let Some(vi) = self.single_selected() else { return };
        let e = self.entry(vi);
        if e.flags & fsx::F_DRIVE != 0 {
            return;
        }
        self.rename = Some(Rename { original: e.name.to_string(), text: e.fname().to_string(), just_started: true });
        self.focus = Some(vi);
        self.reveal_row = Some(vi);
    }

    /// View index of the row being renamed.
    pub fn rename_row(&self) -> Option<usize> {
        let r = self.rename.as_ref()?;
        self.view.iter().position(|&ei| *self.entries[ei as usize].name == *r.original)
    }

    /// Applies a successful rename to the in-memory listing right away; the
    /// follow-up refresh then confirms it against the disk.
    pub fn apply_rename(&mut self, original: &str, new_name: &str, show_hidden: bool) {
        if let Some(e) = self.entries.iter_mut().find(|e| &*e.name == original) {
            let prefix = e.name[..e.name_start as usize].to_string();
            e.name = format!("{prefix}{new_name}").into_boxed_str();
            let name = e.name.clone();
            fsx::sort_entries(&mut self.entries, self.sort, self.asc);
            self.rebuild_view(show_hidden);
            self.restore_focus(Some(name));
            self.reveal_row = self.focus;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_folder_sizes_reorder_a_list_by_size() {
        let dir = std::env::temp_dir().join(format!("blitz-tab-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut cache = DirCache::default();
        let mut tab = Tab::new(1, dir.clone(), (SortKey::Size, false), &mut cache, &Context::default());
        tab.load = None;

        // A fresh listing: folders have no size yet, so they stand in name order.
        let folder = |name: &str| Entry::new(name.to_string(), 0, 0, fsx::F_DIR);
        tab.entries = vec![folder("small"), folder("big"), folder("middle"), folder("unknown"), Entry::new("file.bin".to_string(), 50, 0, 0)];
        fsx::sort_entries(&mut tab.entries, tab.sort, tab.asc);
        tab.rebuild_view(true);
        let names = |tab: &Tab| tab.view.iter().map(|&i| tab.entries[i as usize].name.to_string()).collect::<Vec<_>>();
        assert_eq!(names(&tab), ["big", "middle", "small", "unknown", "file.bin"]);

        // One size comes from the row on screen, the others are known for rows that are not.
        let at = tab.entries.iter().position(|e| &*e.name == "small").unwrap();
        let sizes = [("big", 900u64), ("middle", 500)];
        let mut known = |path: &Path, _: i64| sizes.iter().find(|(name, _)| path.ends_with(name)).map(|(_, size)| *size);
        assert!(tab.set_known_sizes(&[(at, 10)], true, &mut known));
        assert_eq!(names(&tab), ["big", "middle", "small", "unknown", "file.bin"]);
        let size_of = |tab: &Tab, name: &str| tab.entries.iter().find(|e| &*e.name == name).unwrap().size;
        assert_eq!((size_of(&tab, "big"), size_of(&tab, "middle"), size_of(&tab, "small")), (900, 500, 10));

        // Smallest first: the folder without a size leads, the rest follow by size.
        tab.set_sort(SortKey::Size, true);
        assert_eq!(names(&tab), ["unknown", "small", "middle", "big", "file.bin"]);

        // In a list ordered by name nothing moves, and nobody is asked about other rows.
        tab.set_sort(SortKey::Name, true);
        assert!(!tab.set_known_sizes(&[(0, 1)], true, &mut |_, _| panic!("not asked")));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
