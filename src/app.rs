//! Application state and behaviour: polling the background workers, keyboard
//! handling, and carrying out the actions the UI asks for. Drawing lives in
//! `view.rs`.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, Context, Event, Id, Key, PointerButton, ViewportCommand};

use crate::fsx::{self, NEED_WIDE_FONTS, SortKey};
use crate::settings::{self, Settings, ViewMode};
use crate::preview::Preview;
use crate::thumbs::Thumbs;
use crate::loader::{self, SizeJob};
use crate::dirsize::DirSizes;
use crate::history::{self, Step};
use crate::index::{self, Index};
use crate::keys::{Combo, Command};
use crate::ops::{self, Atom, Clash, OpKind};
use crate::platform::{self, Place, SidebarMsg};
use crate::tab::{DirCache, Tab};
use crate::{fonts, view};

/// Said when something would change an archive, which is only ever read here.
const READ_ONLY_ARCHIVE: &str = "Only zip archives can be changed here: copy or extract the items first";

/// Colours for one theme. Everything the custom-painted UI uses comes from here.
#[derive(Clone, Copy)]
pub struct Pal {
    pub dark: bool,
    /// File list background.
    pub bg: Color32,
    /// Toolbar, sidebar and status bar.
    pub panel: Color32,
    /// Tab strip.
    pub chrome: Color32,
    /// Text fields.
    pub field: Color32,
    pub border: Color32,
    pub text: Color32,
    pub dim: Color32,
    pub faint: Color32,
    pub accent: Color32,
    pub sel: Color32,
    pub hover: Color32,
    pub error: Color32,
}

impl Pal {
    pub fn new(dark: bool, accent: [u8; 3]) -> Self {
        let accent = Color32::from_rgb(accent[0], accent[1], accent[2]);
        let mix = |a: Color32, b: Color32, t: f32| a.lerp_to_gamma(b, t);
        if dark {
            Pal {
                dark,
                bg: Color32::from_rgb(0x1B, 0x1C, 0x1F),
                panel: Color32::from_rgb(0x23, 0x24, 0x28),
                chrome: Color32::from_rgb(0x16, 0x17, 0x19),
                field: Color32::from_rgb(0x18, 0x19, 0x1C),
                border: Color32::from_rgb(0x34, 0x35, 0x3B),
                text: Color32::from_rgb(0xE4, 0xE5, 0xE9),
                dim: Color32::from_rgb(0x9C, 0x9E, 0xA8),
                faint: Color32::from_rgb(0x5C, 0x5E, 0x66),
                accent: mix(accent, Color32::WHITE, 0.22),
                sel: mix(Color32::from_rgb(0x1B, 0x1C, 0x1F), accent, 0.34),
                hover: Color32::from_rgb(0x2A, 0x2B, 0x30),
                error: Color32::from_rgb(0xF0, 0x7A, 0x6E),
            }
        } else {
            Pal {
                dark,
                bg: Color32::WHITE,
                panel: Color32::from_rgb(0xF4, 0xF5, 0xF7),
                chrome: Color32::from_rgb(0xE6, 0xE8, 0xEC),
                field: Color32::WHITE,
                border: Color32::from_rgb(0xD9, 0xDB, 0xE0),
                text: Color32::from_rgb(0x1D, 0x1E, 0x22),
                dim: Color32::from_rgb(0x66, 0x69, 0x73),
                faint: Color32::from_rgb(0xB4, 0xB7, 0xBF),
                accent: mix(accent, Color32::BLACK, 0.12),
                sel: mix(Color32::WHITE, accent, 0.20),
                hover: Color32::from_rgb(0xEC, 0xEE, 0xF2),
                error: Color32::from_rgb(0xC6, 0x3B, 0x2E),
            }
        }
    }

    pub fn of(ctx: &Context, accent: [u8; 3]) -> Self {
        Self::new(ctx.style().visuals.dark_mode, accent)
    }
}

/// Things the UI asks for. Collected while drawing, applied afterwards, so
/// the drawing code never needs to mutate the whole app.
pub enum Action {
    Navigate(PathBuf),
    NavigateTyped(String),
    NewTabAt(PathBuf),
    Back,
    Forward,
    Up,
    Refresh,
    OpenSelection,
    OpenRow(usize),
    OpenLocation,
    NewTab,
    CloseTab(usize),
    SwitchTab(usize),
    Copy,
    Cut,
    Paste,
    Delete { permanent: bool },
    ConfirmedDelete { paths: Vec<PathBuf>, permanent: bool },
    Rename,
    CommitRename(String),
    CancelRename,
    NewFolder,
    NewFile,
    SelectAll,
    Properties,
    CopyPath,
    /// Open a terminal in this folder, or in the folder being shown.
    Terminal(Option<PathBuf>),
    ToggleHidden,
    EditAddress,
    FocusSearch,
    FilterChanged,
    /// Search below the current folder: by name, or (true) inside files.
    DeepSearch(bool),
    ClearSearch,
    Sort(SortKey),
    CloseDialog,
    CancelOp(usize),
    SetView(ViewMode),
    Undo,
    Redo,
    OpenSettings,
    /// A value in the settings screen changed: restyle and save.
    SettingsChanged,
    ReloadSettings,
    ResetSettings,
    /// Opens the settings file (false) or its folder (true) outside the app.
    RevealSettings(bool),
    TogglePin(PathBuf),
    /// Pin the folder typed into the settings screen.
    PinTyped,
    /// Move a pinned folder up (true) or down its list.
    MovePin(PathBuf, bool),
    /// Take an entry the sidebar finds by itself (Music, a drive...) out of it.
    SidebarRemove(PathBuf),
    /// Show or hide a whole section of the sidebar.
    SidebarSection(crate::settings::SideSection, bool),
    /// Drop one folder from "Recent", or all of them.
    ForgetRecent(Option<PathBuf>),
    SearchEverywhere,
    ToggleSplit,
    /// Switch folder sizes for the folder on screen, and remember it for that folder.
    FolderSizesHere,
    SwitchPane,
    /// A click landed in the pane showing this tab: give it the keyboard.
    FocusPane(usize),
    /// Copy or move the selection into the folder shown in the other pane.
    ToOtherPane { moving: bool },
    PauseOp(u64),
    ToggleTransfers,
    /// Wait for a key press to (re)bind this command; `true` adds a second shortcut.
    CaptureShortcut(Command, bool),
    ClearShortcut(Command),
    ResetShortcuts,
    AddNetwork,
    ConfirmNetwork,
    /// Show the OneDrive dialog: signing in, or who is signed in.
    OneDrive,
    /// Start signing in to OneDrive in the browser.
    OneDriveSignIn,
    OneDriveSignOut,
    /// Put the address of the sign-in page on the clipboard.
    OneDriveCopyLink,
    /// The password typed for an archive: remember it and try again.
    ConfirmPassword,
    /// Give `ssh` the answer to what it asked.
    AnswerSsh,
    RemoveNetwork(PathBuf),
    TogglePreview,
    ApplyBulkRename,
    /// Unpack the selected archives here.
    Extract,
    /// Pack the selection into a zip file here.
    /// Pack the selection into a new archive of this format.
    Compress(crate::archive::Format),
    /// Let the user pick the program to open a file with.
    OpenWith(PathBuf),
    /// Open a file with entry N of `platform::file_openers` (Linux).
    OpenFileWith(PathBuf, usize),
    /// Open a folder with entry N of `platform::folder_openers`.
    OpenFolderWith(PathBuf, usize),
    /// The answer to "these names already exist"; `None` cancels the operation.
    AnswerClash(Option<Clash>),
    /// Files dragged inside the window were dropped on a folder.
    DropInto { sources: Vec<PathBuf>, dest: PathBuf, copy: bool },
    /// A drag left the window: hand the files to the operating system.
    DragOut(Vec<PathBuf>),
}

/// A running file operation plus what to do with the history when it ends.
/// The two-pane view: which tab the other pane shows, and which side has the keyboard.
pub struct Pane {
    pub other: u64,
    pub active_on_right: bool,
}

pub struct Job {
    id: u64,
    pub run: ops::Running,
    /// Where it is going, for the transfer window.
    pub detail: String,
    pub started: Instant,
    /// Bytes per second, smoothed.
    pub speed: f64,
    sample: (Instant, u64),
    record: Record,
    /// For unpacking: the operation itself, to run again if the archive asks for a password.
    retry: Option<OpKind>,
}

impl Job {
    pub fn id(&self) -> u64 {
        self.id
    }
}

enum Record {
    /// A fresh operation: remember it as "<what> of N items".
    New(&'static str),
    /// Undoing this step; when it works, the step becomes redoable.
    Undo(Step),
    /// Carrying out a prepared step for the first time (bulk rename).
    Do(Step),
    /// Redoing this step; when it works, the step becomes undoable again.
    Redo(Step),
}


/// Files being dragged with the mouse inside the window.
pub struct DragState {
    pub paths: Vec<PathBuf>,
    /// Folder under the pointer that would take the drop, set while drawing.
    pub target: Option<PathBuf>,
}

impl DragState {
    /// A folder can take the drop unless the items already live there, or it
    /// is one of the dragged folders (or inside one).
    pub fn accepts(&self, dest: &Path) -> bool {
        !dest.as_os_str().is_empty() && self.paths.iter().all(|p| p.parent() != Some(dest) && !dest.starts_with(p))
    }
}

pub struct Props {
    pub title: String,
    pub rows: Vec<(&'static str, String)>,
    pub has_dirs: bool,
    pub job: Arc<SizeJob>,
}

pub enum Dialog {
    ConfirmDelete { paths: Vec<PathBuf>, permanent: bool },
    Settings,
    Properties(Props),
    Errors { title: String, lines: Vec<String> },
    /// Renaming several items from a pattern.
    BulkRename { paths: Vec<PathBuf>, names: Vec<String>, pattern: String, find: String, replace: String, focus: bool },
    /// Typing the address of a network place to add to the sidebar.
    AddNetwork { focus: bool },
    /// A copy or move met existing names and is waiting for a decision.
    Clash { job: u64, items: Vec<ops::ClashInfo>, choices: Vec<Option<Clash>>, moving: bool },
    /// An archive wants a password (`wrong`: the one given did not open it).
    Password { archive: PathBuf, wrong: bool, retry: Retry, focus: bool },
    /// `ssh` cannot connect to a server without an answer: a password, or
    /// whether a server seen for the first time is to be trusted.
    Ask { question: crate::remote::Question, focus: bool },
    /// Signing in to OneDrive, or who is signed in.
    OneDrive { focus: bool },
}

/// The home folder of a server, looked up in the background for a tab.
struct Home {
    tab: u64,
    found: Result<PathBuf, String>,
    /// Also keep it in the sidebar as a network place.
    keep: bool,
}

/// What to do again once the password for an archive has been typed.
pub enum Retry {
    /// Show the archive's contents (its list of names is protected too).
    Refresh,
    /// Run the unpacking again.
    Op(OpKind),
    /// Open this file from inside the archive.
    Open(String),
}

pub struct Toast {
    pub text: String,
    pub error: bool,
    until: Instant,
}

#[derive(Default)]
pub struct Sidebar {
    pub places: Vec<Place>,
    pub drives: Vec<Place>,
    pub extra_title: &'static str,
    pub extra: Vec<Place>,
    pub cloud: Vec<Place>,
    /// Network shares the system has mounted.
    pub mounted: Vec<Place>,
}

/// Rubber-band selection in progress (start point in list-content coordinates).
pub struct Band {
    pub start: egui::Vec2,
    /// The tab (pane) the box is being drawn in.
    pub tab: u64,
    pub additive: bool,
}

/// Scripted steps for the self-test mode (see `main.rs`): they drive the real
/// UI with synthetic input so behaviour can be checked from screenshots.
pub enum Hook {
    Select(usize),
    Filter(String),
    Deep,
    Props,
    Rename,
    Hidden,
    /// Mouse click at a position in points, with modifiers; `count` 2 is a double click.
    Click { pos: egui::Pos2, button: PointerButton, modifiers: egui::Modifiers, count: u8 },
    Drag(egui::Pos2, egui::Pos2),
    /// One raw pointer step: move, press or release (for pausing mid-drag).
    Pointer { pos: egui::Pos2, pressed: Option<bool> },
    Key(egui::Modifiers, Key),
    /// Turn the mouse wheel over a position: so many lines, down when positive.
    Scroll(egui::Pos2, f32),
    Type(String),
    Wait(u32),
    Shot(PathBuf),
    Resize(f32, f32),
    /// A named action, for things that otherwise need a menu click.
    Do(String),
}

/// Input events to feed into one frame.
struct Injected {
    events: Vec<Event>,
    modifiers: egui::Modifiers,
}

#[derive(Default)]
pub struct Options {
    pub start: Option<PathBuf>,
    pub dark: Option<bool>,
    pub screenshot: Option<PathBuf>,
    pub hooks: Vec<Hook>,
    /// Ignore saved settings and do not save any (a throwaway window).
    pub fresh: bool,
    /// Folders that later launches ask this window to open.
    pub incoming: Option<Receiver<PathBuf>>,
    /// Load and save settings even though this is a scripted run.
    pub persist: bool,
}

impl Options {
    /// A scripted run: isolated from the real mouse and, unless asked
    /// otherwise, from the saved settings.
    pub fn selftest(&self) -> bool {
        self.screenshot.is_some() || !self.hooks.is_empty()
    }

    /// Name of the folder that holds this run's settings and window state.
    pub fn profile(&self) -> &'static str {
        match (self.selftest() || self.fresh, self.persist) {
            (false, _) => "blitz",
            (true, true) => "blitz-selftest",
            // Never written, so nothing is ever read back either.
            (true, false) => "blitz-scratch",
        }
    }
}

struct Shot {
    path: PathBuf,
    settle: u32,
    requested: bool,
}

pub struct App {
    pub tabs: Vec<Tab>,
    pub active: usize,
    next_tab_id: u64,
    cache: DirCache,
    /// Everything configurable; mirrored in the settings file.
    pub settings: Settings,
    pub settings_path: Option<PathBuf>,
    /// What the settings file last contained, to save only real changes.
    saved_settings: String,
    /// The start-folder text being edited in the settings screen.
    pub start_folder_text: String,
    /// The folder being typed into "Add a folder" in the settings screen.
    pub pin_text: String,

    pub side: Sidebar,
    side_tx: Sender<SidebarMsg>,
    side_rx: Receiver<SidebarMsg>,

    clip: Option<arboard::Clipboard>,
    /// Our own copy of the last copied paths, for systems without a file clipboard.
    local_clip: Vec<PathBuf>,
    os_clip_ok: bool,
    /// Paths marked by Cut (drawn faded; pasting them moves instead of copies).
    pub cut: HashSet<PathBuf>,

    pub ops: Vec<Job>,
    next_job_id: u64,
    pub toast: Option<Toast>,
    notes_tx: Sender<String>,
    notes_rx: Receiver<String>,
    pub dialog: Option<Dialog>,

    pub address_edit: Option<String>,
    pub address_focus: bool,
    pub focus_search: bool,
    pub thumbs: Thumbs,
    /// Sync status of the files in cloud folders (Linux).
    pub cloud: crate::cloud::Cloud,
    /// What draws the window ("OpenGL: ..."), for the settings screen.
    pub drawn_with: String,
    pub preview: Preview,
    pub band: Option<Band>,
    pub pane: Option<Pane>,
    pub dir_sizes: DirSizes,
    /// Every file name on the fixed disks, for searching the whole computer.
    pub index: Index,
    /// When the last scan of the disks was started.
    index_started: Option<Instant>,
    /// The file the index is kept in between runs; None in scripted runs.
    index_store: Option<PathBuf>,
    index_was_building: bool,
    /// Set by the folder watcher when too much changed at once to follow one by one.
    index_stale: Arc<AtomicBool>,
    /// The transfer window is open.
    pub show_transfers: bool,
    /// The command whose shortcut is being changed (settings screen).
    pub capturing: Option<Command>,
    capture_adds: bool,
    /// The user closed the transfer window; do not pop it up again for these operations.
    transfers_dismissed: bool,
    /// Text typed in the "add network place" dialog.
    pub network_text: String,
    /// What `ssh` asks before it can connect to a server.
    questions: Receiver<crate::remote::Question>,
    /// Where the sign-in to OneDrive is kept for this profile (its name and
    /// folder); no folder for a run that saves nothing.
    onedrive_home: (&'static str, Option<PathBuf>),
    /// The application ID typed in the OneDrive dialog.
    pub onedrive_text: String,
    /// A sign-in to OneDrive that is waiting for the browser.
    pub signing_in: Option<crate::onedrive::SignIn>,
    /// Why the last sign-in did not work.
    pub onedrive_note: Option<String>,
    homes_tx: Sender<Home>,
    homes_rx: Receiver<Home>,
    /// What is typed in the password dialog. Emptied as soon as it has been used.
    pub password_text: String,
    /// The file last opened from inside an archive (archive, path inside), to
    /// open it again once a password has been given.
    opened_from_archive: Option<(PathBuf, String)>,
    pub drag: Option<DragState>,
    /// What was last handed to the OS as a drag, to recognise it coming back.
    last_drag_out: Option<(Vec<PathBuf>, Instant)>,
    pub page_rows: usize,
    /// Tiles per row in the icon view (1 in the details view).
    pub grid_cols: usize,
    undo: Vec<Step>,
    redo: Vec<Step>,
    /// Where replaced and permanently deleted items wait for a possible undo.
    holding: Option<PathBuf>,
    pub selftest: bool,
    persist: bool,
    /// --dark / --light on the command line wins over the setting for this run.
    forced_theme: Option<bool>,

    watch_tx: Sender<Option<PathBuf>>,
    watched: Option<PathBuf>,
    fs_dirty: Arc<AtomicBool>,
    refresh_at: Option<Instant>,
    last_auto_refresh: Instant,

    v_down: bool,
    wide_fonts: bool,
    last_title: String,
    hooks: Vec<Hook>,
    /// When the last scripted click was sent, so two scripted clicks never merge into a double-click.
    last_scripted_click: Instant,
    inject: std::collections::VecDeque<Injected>,
    pending_shot: Option<PathBuf>,
    shot: Option<Shot>,
    incoming: Option<Receiver<PathBuf>>,
}

pub fn address_id() -> Id {
    Id::new("blitz-address")
}
pub fn search_id() -> Id {
    Id::new("blitz-search")
}
pub fn start_folder_id() -> Id {
    Id::new("blitz-start-folder")
}
pub fn bulk_id(field: u8) -> Id {
    Id::new(("blitz-bulk", field))
}
pub fn network_id() -> Id {
    Id::new("blitz-network")
}
pub fn pin_field_id() -> Id {
    Id::new("blitz-pin-folder")
}
/// The search box of the preview pane.
/// The password box of the dialog that asks for an archive's password.
pub fn password_id() -> Id {
    Id::new("blitz-archive-password")
}
/// The search box of the preview pane.
pub fn preview_find_id() -> Id {
    Id::new("blitz-preview-find")
}
/// The "go to page" box of the preview pane.
pub fn preview_page_id() -> Id {
    Id::new("blitz-preview-page")
}
pub fn rename_id() -> Id {
    Id::new("blitz-rename")
}

/// The ids of every text field in the app. Keyboard focus is only ever left
/// on one of these; anything else is driven by shortcuts.
pub fn is_text_id(id: Id) -> bool {
    id == address_id() || id == search_id() || id == rename_id() || id == start_folder_id() || id == network_id() || id == pin_field_id() || id == preview_find_id() || id == preview_page_id() || id == password_id() || (0..3).any(|f| id == bulk_id(f))
}

/// Applies the look-and-feel settings: theme, accent colour, interface size, date style.
fn apply_look(ctx: &Context, settings: &Settings, forced_theme: Option<bool>) {
    use egui::ThemePreference;
    view::setup_style(ctx, settings.accent);
    let theme = match (forced_theme, settings.theme) {
        (Some(true), _) | (None, settings::ThemeChoice::Dark) => ThemePreference::Dark,
        (Some(false), _) | (None, settings::ThemeChoice::Light) => ThemePreference::Light,
        (None, settings::ThemeChoice::System) => ThemePreference::System,
    };
    ctx.set_theme(theme);
    if (ctx.zoom_factor() - settings.zoom).abs() > 0.001 {
        ctx.set_zoom_factor(settings.zoom);
    }
    settings.date.make_current();
}

/// True while one of our text fields has keyboard focus.
pub fn text_focused(ctx: &Context) -> bool {
    ctx.memory(|m| m.focused()).is_some_and(is_text_id)
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, opts: Options) -> Self {
        let ctx = &cc.egui_ctx;
        fonts::install_base(ctx);
        crate::instance::set_waker(ctx);

        let (side_tx, side_rx) = channel();
        platform::scan_sidebar(side_tx.clone(), ctx.clone());
        // Read the programs offered for folders now, so the right-click menu never waits for it.
        std::thread::spawn(|| {
            platform::folder_openers();
        });
        let (notes_tx, notes_rx) = channel();
        let (homes_tx, homes_rx) = channel();
        let fs_dirty = Arc::new(AtomicBool::new(false));
        let index = Index::new();
        let index_stale = Arc::new(AtomicBool::new(false));
        let watch_tx = spawn_watcher(fs_dirty.clone(), index.clone(), index_stale.clone(), ctx.clone());

        let selftest = opts.selftest();
        let persist = opts.persist || !(selftest || opts.fresh);
        // The settings file; scripted runs get their own so they never touch the real one.
        let settings_path = Settings::file_path(opts.profile());
        let index_store = if persist { crate::settings::index_file(opts.profile()) } else { None };
        let onedrive_home = (opts.profile(), settings_path.as_deref().filter(|_| persist).and_then(Path::parent).map(Path::to_path_buf));
        let prefs = match &settings_path {
            Some(path) if persist => Settings::load(path)
                // Before there was a settings file, a few options lived in the window-state file.
                .or_else(|| cc.storage.and_then(|s| s.get_string("blitz-settings")).map(|t| Settings::parse(&t)))
                .unwrap_or_default(),
            _ => Settings::default(),
        };
        // Before any tab is opened: one of them may start on OneDrive.
        crate::onedrive::configure(&prefs.onedrive_app, onedrive_home.0, onedrive_home.1.clone());
        let saved_settings = prefs.to_text();
        let start_folder_text = match &prefs.start {
            settings::StartIn::Folder(p) => p.to_string_lossy().into_owned(),
            _ => String::new(),
        };
        let past = if persist { cc.storage.and_then(|s| s.get_string(history::STORAGE_KEY)) } else { None };
        let (undo, redo) = past.map(|text| history::parse(&text)).unwrap_or_default();
        let holding = prepare_holding(selftest || opts.fresh);
        crate::arcview::sweep_temp();

        apply_look(ctx, &prefs, opts.dark);

        let mut cache = DirCache::default();
        let start = opts.start.unwrap_or_else(|| match &prefs.start {
            settings::StartIn::Folder(p) if p.is_dir() || crate::remote::is_remote(p) => p.clone(),
            settings::StartIn::Last => prefs.last_folder.clone().filter(|p| p.is_dir() || crate::remote::is_remote(p)).unwrap_or_else(platform::home_dir),
            _ => platform::home_dir(),
        });
        let first = Tab::new(1, start, (prefs.sort, prefs.asc), &mut cache, ctx);
        let forced_theme = opts.dark;

        let mut app = App {
            tabs: vec![first],
            active: 0,
            next_tab_id: 2,
            cache,
            settings: prefs,
            settings_path,
            saved_settings,
            start_folder_text,
            pin_text: String::new(),
            side: Sidebar::default(),
            side_tx,
            side_rx,
            clip: None,
            local_clip: Vec::new(),
            os_clip_ok: false,
            cut: HashSet::new(),
            ops: Vec::new(),
            next_job_id: 1,
            toast: None,
            notes_tx,
            notes_rx,
            dialog: None,
            address_edit: None,
            address_focus: false,
            focus_search: false,
            thumbs: Thumbs::new(),
            cloud: crate::cloud::Cloud::new(),
            drawn_with: crate::draw::describe(cc),
            preview: Preview::new(),
            band: None,
            pane: None,
            dir_sizes: DirSizes::new(),
            index,
            index_started: None,
            index_store,
            index_was_building: false,
            index_stale,
            show_transfers: false,
            capturing: None,
            capture_adds: false,
            transfers_dismissed: false,
            network_text: String::new(),
            questions: crate::remote::attach(ctx),
            onedrive_home,
            onedrive_text: String::new(),
            signing_in: None,
            onedrive_note: None,
            homes_tx,
            homes_rx,
            password_text: String::new(),
            opened_from_archive: None,
            drag: None,
            last_drag_out: None,
            page_rows: 20,
            grid_cols: 1,
            undo,
            redo,
            holding,
            selftest,
            persist,
            forced_theme,
            watch_tx,
            watched: None,
            fs_dirty,
            refresh_at: None,
            last_auto_refresh: Instant::now(),
            v_down: false,
            wide_fonts: false,
            last_title: String::new(),
            hooks: opts.hooks,
            last_scripted_click: Instant::now(),
            inject: Default::default(),
            pending_shot: None,
            shot: opts.screenshot.map(|path| Shot { path, settle: 0, requested: false }),
            incoming: opts.incoming,
        };
        // Two panes were open last time: open them again.
        if app.settings.split {
            app.settings.split = false;
            app.toggle_split(ctx);
        }
        app
    }

    pub fn tab(&self) -> &Tab {
        &self.tabs[self.active]
    }

    /// Writes the settings file if anything changed since it was last written.
    pub fn save_settings(&mut self) {
        self.settings.sort = self.tab().sort;
        self.settings.asc = self.tab().asc;
        let here = self.tab().path.clone();
        self.settings.last_folder = Some(here).filter(|p| !p.as_os_str().is_empty());
        if !self.persist {
            return;
        }
        let text = self.settings.to_text();
        if text == self.saved_settings {
            return;
        }
        if !self.settings.keep_index
            && let Some(store) = &self.index_store
        {
            // Switched off: the saved list of names goes away as well.
            let _ = std::fs::remove_file(store);
        }
        if let Some(path) = &self.settings_path {
            if self.settings.save(path).is_ok() {
                self.saved_settings = text;
            }
        }
    }

    /// Applies a change made in the settings screen: restyle and save.
    pub fn settings_changed(&mut self, ctx: &Context) {
        apply_look(ctx, &self.settings, self.forced_theme);
        let hidden = self.settings.show_hidden;
        for tab in &mut self.tabs {
            tab.refilter(hidden);
        }
        self.save_settings();
    }

    /// Re-reads the settings file after it was edited by hand.
    fn reload_settings(&mut self, ctx: &Context) {
        let loaded = self.settings_path.as_deref().and_then(Settings::load);
        match loaded {
            Some(fresh) => {
                self.saved_settings = fresh.to_text();
                self.start_folder_text = match &fresh.start {
                    settings::StartIn::Folder(p) => p.to_string_lossy().into_owned(),
                    _ => String::new(),
                };
                self.settings = fresh;
                self.configure_onedrive();
                self.settings_changed(ctx);
                self.say("Settings reloaded from the file");
            }
            None => self.complain("The settings file could not be read."),
        }
    }

    /// How long a permanent delete stays undoable (zero: not at all).
    fn hold_for(&self) -> Duration {
        Duration::from_secs(self.settings.hold_minutes as u64 * 60)
    }

    /// What Ctrl+Z would undo, for the menu.
    pub fn undo_label(&self) -> Option<String> {
        self.undo.last().map(|s| s.label.clone())
    }

    /// What Ctrl+Y would redo.
    pub fn redo_label(&self) -> Option<String> {
        self.redo.last().map(|s| s.label.clone())
    }

    /// Records a new step. Doing something new ends the redo branch.
    fn remember(&mut self, step: Step) {
        self.undo.push(step);
        while self.undo.len() > history::MAX_STEPS {
            let old = self.undo.remove(0);
            self.discard(old);
        }
        for old in std::mem::take(&mut self.redo) {
            self.discard(old);
        }
    }

    /// Lets go of a step for good, erasing whatever it kept in the holding area.
    fn discard(&mut self, step: Step) {
        let Some(holding) = &self.holding else { return };
        let held = step.held(holding);
        if held.is_empty() {
            return;
        }
        std::thread::spawn(move || {
            for path in held {
                let _ = ops::erase(&path);
                if let Some(slot) = path.parent() {
                    let _ = std::fs::remove_dir(slot);
                }
            }
        });
    }

    /// Held items are only kept for a while: after that the delete is final.
    fn expire_held(&mut self, ctx: &Context) {
        let mut next: Option<Duration> = None;
        let hold = self.hold_for();
        for stack in [0, 1] {
            let steps = if stack == 0 { &mut self.undo } else { &mut self.redo };
            let mut expired = Vec::new();
            let mut i = 0;
            while i < steps.len() {
                let age = steps[i].at.elapsed();
                if steps[i].staged && age >= hold {
                    expired.push(steps.remove(i));
                } else {
                    if steps[i].staged {
                        let left = hold - age;
                        next = Some(next.map_or(left, |n| n.min(left)));
                    }
                    i += 1;
                }
            }
            for step in expired {
                self.discard(step);
            }
        }
        if let Some(left) = next {
            ctx.request_repaint_after(left + Duration::from_millis(50));
        }
    }

    fn set_view(&mut self, mode: ViewMode) {
        if self.settings.view != mode {
            self.settings.view = mode;
            self.band = None;
            for tab in &mut self.tabs {
                // Row heights differ between the views: keep the cursor in sight.
                tab.set_scroll = Some(0.0);
                tab.reveal_row = tab.focus;
            }
        }
    }

    fn tab_mut(&mut self) -> &mut Tab {
        &mut self.tabs[self.active]
    }

    pub fn say(&mut self, text: impl Into<String>) {
        self.toast = Some(Toast { text: text.into(), error: false, until: Instant::now() + Duration::from_secs(4) });
    }

    /// Opens the dialog that asks for an archive's password, unless another dialog is up.
    fn ask_password(&mut self, archive: PathBuf, wrong: bool, retry: Retry) {
        if self.dialog.is_none() {
            self.password_text.clear();
            self.dialog = Some(Dialog::Password { archive, wrong, retry, focus: true });
        }
    }

    pub fn complain(&mut self, text: impl Into<String>) {
        self.toast = Some(Toast { text: text.into(), error: true, until: Instant::now() + Duration::from_secs(7) });
    }

    // ------------------------------------------------------------------
    // Per-frame housekeeping
    // ------------------------------------------------------------------

    fn poll(&mut self, ctx: &Context) {
        while let Ok(msg) = self.side_rx.try_recv() {
            match msg {
                SidebarMsg::Places(p) => self.side.places = p,
                SidebarMsg::Drives(d) => self.side.drives = d,
                SidebarMsg::Cloud(c) => self.side.cloud = c,
                SidebarMsg::Mounted(m) => self.side.mounted = m,
                SidebarMsg::Extra(title, e) => {
                    self.side.extra_title = title;
                    self.side.extra = e;
                }
            }
        }
        // Another launch asked this window to open a folder.
        let asked: Vec<PathBuf> = self.incoming.as_ref().map(|rx| rx.try_iter().collect()).unwrap_or_default();
        for folder in asked {
            let folder = if folder.as_os_str().is_empty() { platform::home_dir() } else { folder };
            self.open_tab(folder, ctx);
            ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(ViewportCommand::Focus);
        }
        while let Ok(note) = self.notes_rx.try_recv() {
            // A file that could not be opened from an archive for want of a password.
            match (crate::archive::wants_password(&note), self.opened_from_archive.clone()) {
                (Some(wrong), Some((archive, inner))) if self.dialog.is_none() => self.ask_password(archive, wrong, Retry::Open(inner)),
                _ => self.complain(note),
            }
        }

        // A sign-in to OneDrive came back from the browser.
        if let Some(outcome) = self.signing_in.as_ref().and_then(|waiting| waiting.done.try_recv().ok()) {
            self.signing_in = None;
            match outcome {
                Ok(who) => {
                    self.say(format!("Signed in to OneDrive as {who}"));
                    self.settings.onedrive_account = who;
                    let top = crate::onedrive::root();
                    if !self.settings.network.contains(&top) {
                        self.settings.network.push(top.clone());
                    }
                    self.save_settings();
                    if matches!(self.dialog, Some(Dialog::OneDrive { .. })) {
                        self.dialog = None;
                    }
                    // Tabs that were waiting for this show their folder now;
                    // otherwise the tab on screen goes to the top of OneDrive.
                    let hidden = self.settings.show_hidden;
                    let mut shown = false;
                    for tab in self.tabs.iter_mut().filter(|tab| crate::onedrive::is(&tab.path)) {
                        shown = true;
                        tab.refresh(ctx);
                    }
                    if !shown {
                        self.address_edit = None;
                        self.tabs[self.active].navigate(top, &mut self.cache, ctx, hidden);
                    }
                    ctx.send_viewport_cmd(ViewportCommand::Focus);
                }
                Err(why) => {
                    self.onedrive_note = Some(why);
                    if self.dialog.is_none() {
                        self.dialog = Some(Dialog::OneDrive { focus: false });
                    }
                }
            }
        }
        // Something needed OneDrive and nobody is signed in (any more).
        if crate::onedrive::sign_in_wanted() && self.signing_in.is_none() {
            if !self.settings.onedrive_account.is_empty() {
                self.settings.onedrive_account.clear();
                self.save_settings();
            }
            if self.dialog.is_none() {
                self.open_onedrive_dialog();
            }
        }

        // ssh has a question, and nothing else is being asked.
        if self.dialog.is_none() {
            if let Ok(question) = self.questions.try_recv() {
                self.password_text.clear();
                self.dialog = Some(Dialog::Ask { question, focus: true });
            }
        }
        while let Ok(home) = self.homes_rx.try_recv() {
            match home.found {
                Ok(path) => {
                    if home.keep && !self.settings.network.contains(&path) {
                        self.settings.network.push(path.clone());
                        self.save_settings();
                    }
                    let hidden = self.settings.show_hidden;
                    if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == home.tab) {
                        tab.navigate(path, &mut self.cache, ctx, hidden);
                    }
                }
                Err(why) => self.complain(why),
            }
        }

        let hidden = self.settings.show_hidden;
        let mut locked = None;
        for (i, tab) in self.tabs.iter_mut().enumerate() {
            if tab.poll(hidden) && i == self.active && !tab.loading {
                // An archive that keeps even its list of names behind a password.
                if let (Some((archive, _)), Some(wrong)) = (&tab.archive, tab.error.as_deref().and_then(crate::archive::wants_password)) {
                    locked = Some((archive.clone(), wrong));
                }
            }
        }
        if let Some((archive, wrong)) = locked {
            self.ask_password(archive, wrong, Retry::Refresh);
        }
        self.thumbs.poll();

        // Folder sizes that finished: write them into whichever listing shows that folder.
        // A finished scan of the disks: searches of the whole computer run again.
        let building = matches!(self.index.status(), index::Status::Building { .. });
        if std::mem::replace(&mut self.index_was_building, building) && !building {
            for tab in &mut self.tabs {
                if tab.everywhere.is_some() && tab.search.is_some() && !tab.loading {
                    tab.refresh(ctx);
                }
            }
        }
        for (folder, size) in self.dir_sizes.poll() {
            let (Some(parent), Some(name)) = (folder.parent(), folder.file_name()) else { continue };
            let name = name.to_string_lossy();
            for tab in &mut self.tabs {
                if tab.search.is_none() && tab.path == parent {
                    tab.set_dir_size(&name, size, hidden);
                }
            }
        }

        // Transfer speeds, sampled a few times a second.
        for job in &mut self.ops {
            let elapsed = job.sample.0.elapsed().as_secs_f64();
            if elapsed >= 0.3 {
                let done = job.run.progress.done_bytes.load(Ordering::Relaxed);
                let now_speed = done.saturating_sub(job.sample.1) as f64 / elapsed;
                job.speed = if job.speed == 0.0 { now_speed } else { job.speed * 0.6 + now_speed * 0.4 };
                job.sample = (Instant::now(), done);
            }
            // Anything that takes a while gets the transfer window.
            if job.started.elapsed() > Duration::from_millis(900) && !self.transfers_dismissed {
                self.show_transfers = true;
            }
        }
        if self.ops.is_empty() {
            self.show_transfers = false;
            self.transfers_dismissed = false;
        }

        // An operation that met existing names is waiting for a decision.
        if self.dialog.is_none() {
            let waiting = self.ops.iter().find_map(|job| {
                let items = job.run.question.try_recv().ok()?;
                let choices = vec![None; items.len()];
                Some(Dialog::Clash { job: job.id, items, choices, moving: job.run.title == "Moving" })
            });
            if waiting.is_some() {
                self.dialog = waiting;
            }
        }

        // Finished file operations.
        let mut i = 0;
        while i < self.ops.len() {
            match self.ops[i].run.rx.try_recv() {
                Ok(done) => {
                    let job = self.ops.remove(i);
                    self.op_finished(job, done, ctx);
                }
                Err(TryRecvError::Empty) => i += 1,
                Err(TryRecvError::Disconnected) => {
                    self.ops.remove(i);
                }
            }
        }
        if !self.ops.is_empty() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        self.expire_held(ctx);

        // Keep the folder watcher pointed at the active tab.
        let want = Some(self.tab().path.clone()).filter(|p| !p.as_os_str().is_empty());
        if want != self.watched {
            // A folder on a server cannot be watched: F5 shows what changed there.
            let _ = self.watch_tx.send(want.clone().filter(|p| !crate::remote::is_remote(p)));
            if let Some(folder) = &want {
                self.settings.visited(folder);
            }
            self.watched = want;
            self.fs_dirty.store(false, Ordering::Relaxed);
            self.refresh_at = None;
        }

        // The folder changed on disk: refresh shortly, but never in a tight loop.
        if self.fs_dirty.swap(false, Ordering::Relaxed) && self.refresh_at.is_none() {
            self.refresh_at = Some(Instant::now() + Duration::from_millis(150));
        }
        if let Some(at) = self.refresh_at {
            let tab = &self.tabs[self.active];
            let gap = (tab.load_time.unwrap_or_default() * 20).max(Duration::from_millis(400));
            let earliest = at.max(self.last_auto_refresh + gap);
            let now = Instant::now();
            let busy = tab.loading || tab.rename.is_some() || tab.search.is_some() || self.band.is_some();
            if now >= earliest && !busy {
                self.refresh_at = None;
                self.last_auto_refresh = now;
                self.tabs[self.active].refresh(ctx);
            } else if tab.search.is_some() {
                self.refresh_at = None;
            } else {
                ctx.request_repaint_after(earliest.saturating_duration_since(now).max(Duration::from_millis(50)));
            }
        }

        if !self.wide_fonts && NEED_WIDE_FONTS.load(Ordering::Relaxed) {
            self.wide_fonts = true;
            fonts::load_wide(ctx.clone());
        }

        if let Some(t) = &self.toast {
            let now = Instant::now();
            if now >= t.until {
                self.toast = None;
            } else {
                ctx.request_repaint_after(t.until - now);
            }
        }
    }

    fn op_finished(&mut self, job: Job, mut done: ops::Finished, ctx: &Context) {
        let op = job.run;
        let n = op.progress.done_items.load(Ordering::Relaxed);
        // Unpacking that stopped at a password: ask for it and run that part again,
        // instead of listing it as a problem.
        let mut ask = None;
        if let Some(position) = done.errors.iter().position(|e| crate::archive::wants_password(e).is_some()) {
            let wrong = crate::archive::wants_password(&done.errors[position]) == Some(true);
            match job.retry {
                Some(OpKind::Extract { archives, dest }) => {
                    let failed = archives.into_iter().find(|a| done.errors[position].starts_with(&format!("{}: ", a.display())));
                    ask = failed.map(|archive| (archive.clone(), wrong, Retry::Op(OpKind::Extract { archives: vec![archive], dest })));
                }
                Some(OpKind::ExtractItems { archive, inner, dest, bytes }) => {
                    ask = Some((archive.clone(), wrong, Retry::Op(OpKind::ExtractItems { archive, inner, dest, bytes })));
                }
                Some(OpKind::ChangeZip { archive, change }) => {
                    ask = Some((archive.clone(), wrong, Retry::Op(OpKind::ChangeZip { archive, change })));
                }
                _ => {}
            }
            if ask.is_some() {
                done.errors.remove(position);
            }
        }
        let clean = done.errors.is_empty();
        let items = |n: u64| format!("{} item{}", fsx::fmt_count(n), if n == 1 { "" } else { "s" });
        let minutes = self.settings.hold_minutes;

        // Keep the history in step with what actually happened.
        let mut message = None;
        match job.record {
            Record::New(what) => {
                if !done.atoms.is_empty() {
                    // Count what the user acted on, not the bookkeeping moves behind a replace.
                    let acted = if done.created.is_empty() { done.atoms.len() } else { done.created.len() };
                    self.remember(Step::new(format!("{what} of {}", history::count(acted)), done.atoms.clone(), done.staged));
                }
                message = match op.title {
                    "Copying" if n > 0 => Some(format!("Copied {}", items(done.created.len() as u64))),
                    "Moving" if n > 0 => Some(format!("Moved {}", items(done.created.len() as u64))),
                    "Extracting" if !done.created.is_empty() => Some(format!("Extracted to “{}”", done.created[0])),
                    "Unpacking" if !done.created.is_empty() => Some(format!("Extracted {}", items(done.created.len() as u64))),
                    "Compressing" if !done.created.is_empty() => Some(format!("Created “{}”", done.created[0])),
                    "Updating the archive" if clean && !done.cancelled => Some("Archive updated".to_string()),
                    "Uploading" if !done.created.is_empty() => Some(format!("Uploaded {}", items(done.created.len() as u64))),
                    "Downloading" if !done.created.is_empty() => Some(format!("Downloaded {}", items(done.created.len() as u64))),
                    "Deleting from the server" if clean && !done.cancelled => Some(format!("Deleted {} from the server", items(n))),
                    "Deleting from OneDrive" if clean && !done.cancelled => Some(format!("Moved {} to the recycle bin of OneDrive", items(n))),
                    "Deleting" if done.erased > 0 => Some(format!("Deleted {} for good (this drive has no undo)", items(done.erased))),
                    "Deleting" if n > 0 => Some(format!("Deleted {}  ·  Ctrl+Z can still undo this for {minutes} min", items(n))),
                    _ => None,
                };
                if done.skipped > 0 {
                    let skipped = format!("skipped {}", items(done.skipped));
                    message = Some(message.map_or(skipped.clone(), |m| format!("{m}, {skipped}")));
                }
            }
            Record::Undo(step) => {
                if clean && !done.cancelled {
                    message = Some(format!("Undid {}", step.label));
                    self.redo.push(step);
                } else {
                    self.discard(step);
                }
            }
            Record::Do(step) => {
                if clean && !done.cancelled {
                    message = Some(format!("Done: {}", step.label));
                    self.remember(step);
                }
            }
            Record::Redo(step) => {
                if clean && !done.cancelled {
                    message = Some(format!("Redid {}", step.label));
                    self.undo.push(step);
                } else {
                    self.discard(step);
                }
            }
        }

        if !clean {
            self.dialog = Some(Dialog::Errors { title: format!("{} finished with problems", op.title), lines: done.errors });
        } else if let Some((archive, wrong, retry)) = ask {
            self.ask_password(archive, wrong, retry);
        } else if done.cancelled {
            self.say(format!("{} cancelled", op.title));
        } else if let Some(message) = message {
            self.say(message);
        }
        let active = self.active;
        for (i, tab) in self.tabs.iter_mut().enumerate() {
            if tab.search.is_some() {
                continue;
            }
            if i == active && Some(&tab.path) == op.affects.as_ref() && !done.created.is_empty() {
                tab.select_when_loaded(done.created.clone(), false);
            }
            tab.refresh(ctx);
        }
    }

    // ------------------------------------------------------------------
    // Keyboard and mouse shortcuts
    // ------------------------------------------------------------------

    fn keyboard(&mut self, ctx: &Context, actions: &mut Vec<Action>) {
        let typing = text_focused(ctx);
        let modal = self.dialog.is_some();
        let (events, mods) = ctx.input(|i| (i.events.clone(), i.modifiers));
        let hidden = self.settings.show_hidden;

        for ev in &events {
            match ev {
                Event::Key { key, pressed: true, modifiers: m, .. } => {
                    let (ctrl, shift) = (m.command, m.shift);
                    if *key == Key::V {
                        self.v_down = true;
                    }
                    // Changing a shortcut in the settings screen: the next key press is the new one.
                    if let Some(command) = self.capturing {
                        if !matches!(key, Key::Escape) {
                            let combo = Combo::from_press(*key, *m);
                            let mut combos = self.settings.keys.combos(command).to_vec();
                            if self.capture_adds {
                                combos.retain(|c| *c != combo);
                                combos.push(combo);
                            } else {
                                combos = vec![combo];
                            }
                            self.settings.keys.set(command, combos);
                            actions.push(Action::SettingsChanged);
                        }
                        self.capturing = None;
                        continue;
                    }
                    if modal {
                        continue;
                    }
                    // Commands with a (changeable) shortcut.
                    if let Some(command) = self.settings.keys.command_for(*key, *m, typing) {
                        // Space only toggles the preview when it is not part of a typed-ahead name.
                        let swallowed = command == Command::Preview && *key == Key::Space && self.tabs[self.active].typing_ahead();
                        if !swallowed {
                            self.run_command(command, actions);
                            continue;
                        }
                    }
                    if typing {
                        continue;
                    }
                    // Fixed keys: moving around the list.
                    let grid = self.settings.view == ViewMode::Icons;
                    let cols = if grid { self.grid_cols.max(1) } else { 1 };
                    let page = self.page_rows.max(1) * cols;
                    let tab = &mut self.tabs[self.active];
                    let n = tab.view.len();
                    let cur = tab.focus;
                    match key {
                        Key::ArrowDown => tab.move_focus(cur.map_or(0, |f| f + cols), shift, ctrl),
                        Key::ArrowUp => tab.move_focus(cur.map_or(0, |f| if f >= cols { f - cols } else { f }), shift, ctrl),
                        Key::ArrowRight if grid => tab.move_focus(cur.map_or(0, |f| f + 1), shift, ctrl),
                        Key::ArrowLeft if grid => tab.move_focus(cur.map_or(0, |f| f.saturating_sub(1)), shift, ctrl),
                        Key::PageDown => tab.move_focus(cur.map_or(0, |f| f + page), shift, ctrl),
                        Key::PageUp => tab.move_focus(cur.map_or(0, |f| f.saturating_sub(page)), shift, ctrl),
                        // The details list has no use for left and right: with a
                        // document in the preview pane they turn its pages.
                        Key::ArrowRight | Key::ArrowLeft
                            if self.settings.view == ViewMode::Details
                                && self.settings.preview
                                && matches!(self.preview.content, crate::preview::Content::Page { .. }) =>
                        {
                            let page = self.preview.page();
                            let to = if *key == Key::ArrowRight { page + 1 } else { page.saturating_sub(1) };
                            self.preview.turn_to(to, false, ctx);
                        }
                        Key::Home => tab.move_focus(0, shift, ctrl),
                        Key::End => tab.move_focus(n.saturating_sub(1), shift, ctrl),
                        Key::Space if ctrl => {
                            if let Some(f) = cur {
                                tab.toggle(f);
                            }
                        }
                        Key::Escape => {
                            if !tab.filter.is_empty() || tab.search.is_some() {
                                actions.push(Action::ClearSearch);
                            } else {
                                tab.clear_selection();
                                tab.refilter(hidden);
                            }
                        }
                        _ => {}
                    }
                }
                // The windowing layer swallows the Ctrl+V key press and only
                // reports it when the clipboard holds text. Files on the
                // clipboard produce nothing, so paste is recognised by its
                // key release arriving without a matching press.
                Event::Key { key: Key::V, pressed: false, .. } => {
                    if !std::mem::take(&mut self.v_down) && !typing && !modal {
                        actions.push(Action::Paste);
                    }
                }
                Event::Copy if !typing && !modal => {
                    actions.push(if mods.shift { Action::CopyPath } else { Action::Copy });
                }
                // On Windows, Shift+Delete arrives as a "cut" event.
                Event::Cut if !typing && !modal => {
                    if mods.shift && !mods.command {
                        actions.push(Action::Delete { permanent: true });
                    } else {
                        actions.push(Action::Cut);
                    }
                }
                Event::Text(text) if !typing && !modal && !mods.command && !mods.alt => {
                    self.tabs[self.active].type_ahead(text);
                }
                _ => {}
            }
        }

        // Mouse back / forward buttons.
        let (back, forward) = ctx.input(|i| {
            (i.pointer.button_pressed(PointerButton::Extra1), i.pointer.button_pressed(PointerButton::Extra2))
        });
        if back && !modal {
            actions.push(Action::Back);
        }
        if forward && !modal {
            actions.push(Action::Forward);
        }

        // Files dragged in from another application are copied here.
        // Ctrl + mouse wheel (or a pinch) resizes the icons, sliding between the two views.
        let zoom = ctx.input(|i| i.zoom_delta());
        if (zoom - 1.0).abs() > 0.001 && !modal {
            match self.settings.view {
                ViewMode::Details if zoom > 1.0 => {
                    self.settings.icon_size = settings::ICON_MIN;
                    self.set_view(ViewMode::Icons);
                }
                ViewMode::Icons => {
                    let size = self.settings.icon_size * zoom;
                    if size < settings::ICON_MIN * 0.92 {
                        self.set_view(ViewMode::Details);
                    } else {
                        self.settings.icon_size = size.clamp(settings::ICON_MIN, settings::ICON_MAX);
                        let tab = &mut self.tabs[self.active];
                        tab.reveal_row = tab.focus;
                    }
                }
                _ => {}
            }
        }

        let mut dropped: Vec<PathBuf> =
            ctx.input(|i| i.raw.dropped_files.iter().filter_map(|f| f.path.clone()).collect());
        // Our own files dragged out and straight back in: not a copy request.
        if let Some((ours, when)) = &self.last_drag_out {
            let recent = when.elapsed() < Duration::from_secs(3) || platform::os_drag_running();
            if recent && dropped.iter().all(|d| ours.contains(d)) {
                dropped.clear();
            }
        }
        if !dropped.is_empty() {
            let tab = &self.tabs[self.active];
            if tab.path.as_os_str().is_empty() || tab.search.is_some() {
                self.complain("Open a folder first to drop files into it.");
            } else {
                let dest = tab.path.clone();
                self.transfer(dropped, dest, false, ctx);
            }
        }
    }

    /// Searching the whole computer by name (wired up once the index is in place).
    /// Turns the search box into a search of the whole computer.
    fn search_everywhere(&mut self, ctx: &Context) {
        self.ensure_index(ctx, false);
        let hidden = self.settings.show_hidden;
        let tab = &mut self.tabs[self.active];
        tab.everywhere = Some(self.index.clone());
        self.focus_search = true;
        if !tab.filter.trim().is_empty() {
            tab.start_search(ctx, hidden, false);
        }
    }

    /// Scans the disks for the index when that has not happened yet, was a
    /// while ago, or is asked for (`force`). The scan runs in the background;
    /// searches meanwhile are answered from the previous contents.
    fn ensure_index(&mut self, ctx: &Context, force: bool) {
        const STALE: Duration = Duration::from_secs(10 * 60);
        let stale = self.index_started.is_none_or(|at| at.elapsed() > STALE) || self.index_stale.swap(false, Ordering::Relaxed);
        if (force || stale) && !matches!(self.index.status(), index::Status::Building { .. }) {
            let wake = ctx.clone();
            let store = self.index_store.clone().filter(|_| self.settings.keep_index);
            self.index.build_kept(platform::index_roots(), store, move || wake.request_repaint());
            self.index_started = Some(Instant::now());
        }
    }

    /// Turns a command (from a shortcut) into the action that carries it out.
    fn run_command(&mut self, command: Command, actions: &mut Vec<Action>) {
        let n = self.tabs.len();
        actions.push(match command {
            Command::NewTab => Action::NewTab,
            Command::CloseTab => Action::CloseTab(self.active),
            Command::NextTab => Action::SwitchTab((self.active + 1) % n),
            Command::PrevTab => Action::SwitchTab((self.active + n - 1) % n),
            Command::EditAddress => Action::EditAddress,
            Command::Search => Action::FocusSearch,
            Command::SearchEverywhere => Action::SearchEverywhere,
            Command::Refresh => Action::Refresh,
            Command::Back => Action::Back,
            Command::Forward => Action::Forward,
            Command::Up => Action::Up,
            Command::Open => Action::OpenSelection,
            Command::Properties => Action::Properties,
            Command::Recycle => Action::Delete { permanent: false },
            Command::DeletePermanently => Action::Delete { permanent: true },
            Command::Rename => Action::Rename,
            Command::SelectAll => Action::SelectAll,
            Command::NewFolder => Action::NewFolder,
            Command::ToggleHidden => Action::ToggleHidden,
            Command::Settings => Action::OpenSettings,
            Command::Preview => Action::TogglePreview,
            Command::Undo => Action::Undo,
            Command::Redo => Action::Redo,
            Command::ViewDetails => Action::SetView(ViewMode::Details),
            Command::ViewIcons => Action::SetView(ViewMode::Icons),
            Command::ViewMap => Action::SetView(ViewMode::Map),
            Command::FolderSizesHere => Action::FolderSizesHere,
            Command::SplitView => Action::ToggleSplit,
            Command::SwitchPane => Action::SwitchPane,
            Command::CopyToOtherPane => Action::ToOtherPane { moving: false },
            Command::MoveToOtherPane => Action::ToOtherPane { moving: true },
            Command::Terminal => Action::Terminal(None),
        });
    }

    // ------------------------------------------------------------------
    // Two panes
    // ------------------------------------------------------------------

    /// Index of the tab shown in the pane that does not have the keyboard.
    pub fn other_pane(&self) -> Option<usize> {
        let pane = self.pane.as_ref()?;
        self.tabs.iter().position(|t| t.id == pane.other).filter(|&i| i != self.active)
    }

    fn toggle_split(&mut self, ctx: &Context) {
        if self.pane.take().is_some() {
            self.settings.split = false;
        } else {
            // The second pane needs a tab of its own: reuse the neighbour, or open one.
            if self.tabs.len() == 1 {
                let here = self.tab().path.clone();
                let sort = (self.tab().sort, self.tab().asc);
                let id = self.next_tab_id;
                self.next_tab_id += 1;
                let tab = Tab::new(id, here, sort, &mut self.cache, ctx);
                self.tabs.push(tab);
            }
            let other = (self.active + 1) % self.tabs.len();
            self.pane = Some(Pane { other: self.tabs[other].id, active_on_right: false });
            self.settings.split = true;
        }
        self.band = None;
        self.save_settings();
    }

    /// Gives the keyboard to the other pane.
    fn switch_pane(&mut self) {
        let Some(other) = self.other_pane() else { return };
        let mine = self.tabs[self.active].id;
        if let Some(pane) = &mut self.pane {
            pane.other = mine;
            pane.active_on_right = !pane.active_on_right;
        }
        self.active = other;
        self.address_edit = None;
        self.band = None;
    }

    /// After tabs were closed: make sure the second pane still has a tab.
    fn repair_panes(&mut self) {
        let Some(pane) = &mut self.pane else { return };
        let active_id = self.tabs[self.active].id;
        let valid = self.tabs.iter().any(|t| t.id == pane.other) && pane.other != active_id;
        if !valid {
            match self.tabs.iter().find(|t| t.id != active_id) {
                Some(t) => pane.other = t.id,
                None => {
                    self.pane = None;
                    self.settings.split = false;
                }
            }
        }
    }

    // ------------------------------------------------------------------
    // Actions
    // ------------------------------------------------------------------

    fn apply(&mut self, action: Action, ctx: &Context) {
        let hidden = self.settings.show_hidden;
        // Inside an archive the items are not real files. A zip can be changed
        // in a few ways (see `change_archive`), any other archive in none.
        if let Some((archive, _)) = &self.tab().archive {
            let changes = matches!(
                action,
                Action::Cut | Action::Paste | Action::Delete { .. } | Action::Rename | Action::NewFolder | Action::NewFile | Action::Compress(_) | Action::ToOtherPane { moving: true }
            );
            let zip = archive.file_name().is_some_and(|n| crate::archive::can_change(&n.to_string_lossy()));
            let possible = zip && matches!(action, Action::Paste | Action::Delete { .. } | Action::Rename | Action::NewFolder);
            if changes && !possible {
                self.say(match action {
                    _ if !zip => READ_ONLY_ARCHIVE,
                    Action::Cut | Action::ToOtherPane { .. } => "Items are copied out of an archive, not moved: copy them, then delete them here",
                    _ => "Not available inside an archive",
                });
                return;
            }
            if matches!(action, Action::Properties | Action::Terminal(_) | Action::OpenWith(_) | Action::OpenFileWith(..) | Action::OpenFolderWith(..)) {
                self.say("Not available inside an archive: extract the items first");
                return;
            }
        }
        // A folder on a server: its items are not files a program here could
        // read, and what would need them to be is not offered.
        if self.tab().remote
            && matches!(
                action,
                Action::NewFile
                    | Action::Compress(_)
                    | Action::Extract
                    | Action::Properties
                    | Action::Terminal(_)
                    | Action::OpenWith(_)
                    | Action::OpenFileWith(..)
                    | Action::OpenFolderWith(..)
                    | Action::FolderSizesHere
                    | Action::DeepSearch(_)
            )
        {
            self.say(if crate::onedrive::is(&self.tab().path) { "Not available for a folder on OneDrive: copy the items to this computer first" } else { "Not available for a folder on a server: copy the items to this computer first" });
            return;
        }
        match action {
            Action::Navigate(path) => {
                self.address_edit = None;
                self.tabs[self.active].navigate(path, &mut self.cache, ctx, hidden);
            }
            Action::NavigateTyped(text) => {
                if let Some(typed) = crate::remote::typed(&text) {
                    match typed {
                        Ok(place) => self.open_remote(place, false, ctx),
                        Err(why) => self.complain(why),
                    }
                    return;
                }
                let path = platform::normalize_input(&text);
                // A file path opens its folder with the file selected (an archive opens like a folder).
                let browsable = path.file_name().is_some_and(|n| crate::arcview::can_browse(&n.to_string_lossy()));
                let file = (!browsable && path.is_file()).then(|| path.file_name().map(|n| n.to_string_lossy().into_owned())).flatten();
                match (file, path.parent()) {
                    (Some(name), Some(parent)) => {
                        let tab = &mut self.tabs[self.active];
                        tab.navigate(parent.to_path_buf(), &mut self.cache, ctx, hidden);
                        tab.select_when_loaded(vec![name], false);
                    }
                    _ => self.tabs[self.active].navigate(path, &mut self.cache, ctx, hidden),
                }
            }
            Action::NewTabAt(path) => self.open_tab(path, ctx),
            Action::NewTab => self.open_tab(platform::home_dir(), ctx),
            Action::CloseTab(i) => {
                if self.tabs.len() <= 1 {
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                } else if i < self.tabs.len() {
                    self.tabs.remove(i);
                    if self.active > i || self.active >= self.tabs.len() {
                        self.active = self.active.saturating_sub(1);
                    }
                    self.repair_panes();
                }
            }
            Action::SwitchTab(i) => {
                if self.other_pane() == Some(i) {
                    // The tab is already on screen in the other pane: go there.
                    self.switch_pane();
                } else if i < self.tabs.len() && i != self.active {
                    self.active = i;
                    self.address_edit = None;
                    self.band = None;
                    let tab = &mut self.tabs[i];
                    if !tab.loading {
                        tab.refresh(ctx);
                    }
                }
            }
            Action::Back => self.tabs[self.active].back(&mut self.cache, ctx, hidden),
            Action::Forward => self.tabs[self.active].forward(&mut self.cache, ctx, hidden),
            Action::Up => self.tabs[self.active].up(&mut self.cache, ctx, hidden),
            Action::Refresh => {
                self.dir_sizes.clear();
                if self.tab().everywhere.is_some() {
                    self.ensure_index(ctx, true);
                }
                self.tab_mut().refresh(ctx);
                platform::scan_sidebar(self.side_tx.clone(), ctx.clone());
            }
            Action::OpenRow(vi) => {
                if vi < self.tab().view.len() {
                    self.open_row(vi, ctx);
                }
            }
            Action::OpenSelection => {
                if let Some(vi) = self.tab().single_selected() {
                    self.open_row(vi, ctx);
                } else if self.tab().archive.is_none() && !self.tab().remote {
                    let tab = self.tab();
                    let files: Vec<PathBuf> = (0..tab.view.len())
                        .filter(|&vi| tab.entry(vi).selected && !tab.entry(vi).is_dir())
                        .map(|vi| tab.entry_path(vi))
                        .take(16)
                        .collect();
                    for f in files {
                        self.launch(f);
                    }
                }
            }
            Action::OpenLocation => {
                let Some(vi) = self.tab().single_selected() else { return };
                let path = self.tab().entry_path(vi);
                if let (Some(parent), Some(name)) = (path.parent(), path.file_name()) {
                    let name = name.to_string_lossy().into_owned();
                    let tab = &mut self.tabs[self.active];
                    tab.navigate(parent.to_path_buf(), &mut self.cache, ctx, hidden);
                    tab.select_when_loaded(vec![name], false);
                }
            }
            Action::Copy => self.copy_selection(false),
            Action::Cut => self.copy_selection(true),
            Action::Paste => self.paste(ctx),
            Action::Delete { permanent } => {
                let paths = self.tab().selected_paths();
                if paths.is_empty() || self.tab().path.as_os_str().is_empty() {
                    return;
                }
                if self.tab().archive.is_some() || self.tab().remote {
                    // Out of an archive, or on a server, there is no recycle bin to go to: always ask.
                    self.dialog = Some(Dialog::ConfirmDelete { paths, permanent: true });
                } else if permanent || self.settings.confirm_recycle {
                    self.dialog = Some(Dialog::ConfirmDelete { paths, permanent });
                } else {
                    self.run_op(OpKind::Trash { paths }, ctx);
                }
            }
            Action::ConfirmedDelete { paths, permanent } => {
                self.dialog = None;
                if paths.first().is_some_and(|p| crate::remote::is_remote(p)) {
                    self.run_op(OpKind::Remote(crate::remote::Job::Delete { paths }), ctx);
                    return;
                }
                if let Some((archive, folder)) = self.tab().archive.clone() {
                    let gone = paths.iter().filter_map(|p| Some(crate::arcview::join(&folder, &p.file_name()?.to_string_lossy()))).collect();
                    self.run_op(OpKind::ChangeZip { archive, change: crate::archive::Change::Remove(gone) }, ctx);
                    return;
                }
                self.run_op(if permanent { OpKind::Delete { paths } } else { OpKind::Trash { paths } }, ctx);
            }
            Action::Rename => {
                let tab = self.tab();
                if tab.sel_count > 1 && tab.remote {
                    self.say("On a server items are renamed one at a time");
                } else if tab.sel_count > 1 && tab.archive.is_some() {
                    self.say("Inside an archive items are renamed one at a time");
                } else if tab.sel_count > 1 && !tab.path.as_os_str().is_empty() {
                    let paths = tab.selected_paths();
                    let names = paths.iter().map(|p| platform::display_name(p)).collect();
                    self.dialog = Some(Dialog::BulkRename { paths, names, pattern: "{name}".to_string(), find: String::new(), replace: String::new(), focus: true });
                } else {
                    self.tab_mut().begin_rename();
                }
            }
            Action::ApplyBulkRename => self.apply_bulk_rename(ctx),
            Action::CancelRename => self.tab_mut().rename = None,
            Action::CommitRename(new_name) => self.commit_rename(new_name, ctx),
            Action::NewFolder => self.create_item(true, ctx),
            Action::NewFile => self.create_item(false, ctx),
            Action::SelectAll => self.tab_mut().select_all(),
            Action::Properties => self.open_properties(ctx),
            Action::CopyPath => {
                let mut paths = self.tab().selected_paths();
                if paths.is_empty() {
                    paths.push(self.tab().path.clone());
                }
                let text: Vec<String> = paths.iter().map(|p| platform::path_text(p)).collect();
                ctx.copy_text(text.join("\n"));
                self.say("Path copied");
            }
            Action::Terminal(folder) => {
                let dir = folder.unwrap_or_else(|| self.tab().path.clone());
                // "This PC" is a list of drives, not a place a terminal can start in.
                if dir.as_os_str().is_empty() {
                    self.say("Go into a drive or folder first to open a terminal there");
                    return;
                }
                if let Err(e) = platform::open_terminal(&dir) {
                    self.complain(e);
                }
            }
            Action::ToggleHidden => {
                self.settings.show_hidden = !self.settings.show_hidden;
                let hidden = self.settings.show_hidden;
                for tab in &mut self.tabs {
                    tab.refilter(hidden);
                }
                self.say(if hidden { "Showing hidden items" } else { "Hidden items are hidden again" });
            }
            Action::EditAddress => {
                self.address_edit = Some(platform::path_text(&self.tab().path));
                self.address_focus = true;
            }
            Action::FocusSearch => self.focus_search = true,
            Action::FilterChanged => {
                let tab = &mut self.tabs[self.active];
                if tab.everywhere.is_some() && !tab.filter.trim().is_empty() {
                    // The index answers in milliseconds, so it is asked on every keystroke.
                    tab.start_search(ctx, hidden, false);
                } else {
                    if tab.search.is_some() {
                        // Editing the query drops back to live filtering of the folder.
                        let text = std::mem::take(&mut tab.filter);
                        tab.end_search(ctx, hidden);
                        tab.filter = text;
                    }
                    tab.refilter(hidden);
                }
            }
            Action::DeepSearch(inside) => self.tabs[self.active].start_search(ctx, hidden, inside),
            Action::ClearSearch => {
                let tab = &mut self.tabs[self.active];
                tab.filter.clear();
                tab.everywhere = None;
                if tab.search.is_some() {
                    tab.end_search(ctx, hidden);
                } else {
                    tab.refilter(hidden);
                }
            }
            Action::Sort(key) => self.tabs[self.active].set_sort(key, hidden),
            Action::CloseDialog => {
                match &self.dialog {
                    Some(Dialog::Properties(p)) => p.job.cancel.store(true, Ordering::Relaxed),
                    // Dismissing the question cancels the operation that asked it.
                    Some(Dialog::Clash { job, .. }) => {
                        if let Some(job) = self.ops.iter().find(|j| j.id == *job) {
                            let _ = job.run.answer.send(None);
                        }
                    }
                    // Closing the dialog gives up a sign-in that is waiting.
                    Some(Dialog::OneDrive { .. }) => self.signing_in = None,
                    _ => {}
                }
                self.dialog = None;
                self.password_text.clear();
            }
            Action::CancelOp(i) => {
                if let Some(op) = self.ops.get(i) {
                    op.run.progress.cancel.store(true, Ordering::Relaxed);
                }
            }
            Action::SetView(mode) => self.set_view(mode),
            Action::ToggleSplit => self.toggle_split(ctx),
            Action::SwitchPane => self.switch_pane(),
            Action::FocusPane(index) => {
                if self.other_pane() == Some(index) {
                    self.switch_pane();
                }
            }
            Action::ToOtherPane { moving } => {
                let Some(other) = self.other_pane() else {
                    self.say("Turn on the two-pane view first (F8)");
                    return;
                };
                let sources = self.tab().selected_paths();
                let dest = self.tabs[other].path.clone();
                if sources.is_empty() || dest.as_os_str().is_empty() || self.tabs[other].search.is_some() {
                    return;
                }
                self.transfer(sources, dest, moving, ctx);
            }
            Action::PauseOp(id) => {
                if let Some(job) = self.ops.iter().find(|j| j.id == id) {
                    let paused = &job.run.progress.paused;
                    paused.store(!paused.load(Ordering::Relaxed), Ordering::Relaxed);
                }
            }
            Action::ToggleTransfers => {
                self.show_transfers = !self.show_transfers;
                self.transfers_dismissed = !self.show_transfers;
            }
            Action::CaptureShortcut(command, add) => {
                self.capturing = Some(command);
                self.capture_adds = add;
            }
            Action::ClearShortcut(command) => {
                self.settings.keys.set(command, Vec::new());
                self.settings_changed(ctx);
            }
            Action::ResetShortcuts => {
                self.settings.keys = crate::keys::Keymap::default();
                self.settings_changed(ctx);
            }
            Action::AddNetwork => {
                self.network_text.clear();
                self.dialog = Some(Dialog::AddNetwork { focus: true });
            }
            Action::OneDrive => self.open_onedrive_dialog(),
            Action::OneDriveSignIn => {
                let typed = self.onedrive_text.trim().to_string();
                if crate::onedrive::app_id_ok(&typed) && typed != self.settings.onedrive_app {
                    self.settings.onedrive_app = typed;
                    self.save_settings();
                }
                self.configure_onedrive();
                self.onedrive_note = None;
                if crate::onedrive::has_app() {
                    self.signing_in = Some(crate::onedrive::sign_in(ctx));
                } else {
                    self.onedrive_note = Some("That is not an application ID. It looks like 1a2b3c4d-0000-0000-0000-123456789abc.".to_string());
                }
            }
            Action::OneDriveSignOut => {
                crate::onedrive::sign_out();
                self.signing_in = None;
                self.settings.onedrive_account.clear();
                let top = crate::onedrive::root();
                self.settings.network.retain(|p| *p != top);
                self.save_settings();
                self.dialog = None;
                // Tabs that showed OneDrive go home.
                let hidden = self.settings.show_hidden;
                for tab in self.tabs.iter_mut().filter(|tab| crate::onedrive::is(&tab.path)) {
                    tab.navigate(platform::home_dir(), &mut self.cache, ctx, hidden);
                }
                self.say("Signed out of OneDrive on this computer");
            }
            Action::OneDriveCopyLink => {
                let link = self.signing_in.as_ref().and_then(|waiting| waiting.link.lock().unwrap().clone());
                if let Some(link) = link {
                    ctx.copy_text(link);
                    self.say("Address copied: paste it into a browser");
                }
            }
            Action::ConfirmNetwork => {
                self.dialog = None;
                if let Some(typed) = crate::remote::typed(&self.network_text) {
                    match typed {
                        Ok(place) => self.open_remote(place, true, ctx),
                        Err(why) => self.complain(why),
                    }
                    return;
                }
                match platform::network_place(&self.network_text) {
                    Ok(place) => {
                        if !self.settings.network.contains(&place) {
                            self.settings.network.push(place.clone());
                            self.save_settings();
                        }
                        let hidden = self.settings.show_hidden;
                        self.tabs[self.active].navigate(place, &mut self.cache, ctx, hidden);
                    }
                    Err(why) => self.complain(why),
                }
            }
            Action::ConfirmPassword => {
                let Some(Dialog::Password { archive, retry, .. }) = self.dialog.take() else { return };
                let password = std::mem::take(&mut self.password_text);
                if password.is_empty() {
                    return;
                }
                crate::archive::set_password(&archive, &password);
                match retry {
                    Retry::Refresh => {
                        for tab in &mut self.tabs {
                            if tab.archive.as_ref().is_some_and(|(file, _)| *file == archive) {
                                tab.refresh(ctx);
                            }
                        }
                    }
                    Retry::Op(kind) => self.run_op(kind, ctx),
                    Retry::Open(inner) => {
                        self.opened_from_archive = Some((archive.clone(), inner.clone()));
                        crate::arcview::open_item(archive, inner, self.notes_tx.clone());
                    }
                }
            }
            Action::AnswerSsh => {
                let Some(Dialog::Ask { question, .. }) = self.dialog.take() else { return };
                let answer = if question.yes_no() { "yes".to_string() } else { std::mem::take(&mut self.password_text) };
                let _ = question.reply.send(Some(answer));
            }
            Action::RemoveNetwork(place) => {
                self.settings.network.retain(|p| *p != place);
                self.save_settings();
            }
            Action::SearchEverywhere => self.search_everywhere(ctx),
            Action::FolderSizesHere => {
                let tab = self.tab();
                if tab.archive.is_some() {
                    self.say("Folders inside an archive always show their size");
                } else if tab.path.as_os_str().is_empty() || tab.search.is_some() {
                    self.say("Open a folder first: folder sizes are switched per folder");
                } else {
                    let folder = tab.path.clone();
                    let shown = !self.settings.sizes_shown_in(&folder);
                    self.settings.set_sizes_in(&folder, shown);
                    self.save_settings();
                    let key = self.settings.keys.label(Command::FolderSizesHere);
                    let again = if key.is_empty() { String::new() } else { format!("  ·  {key} switches back") };
                    self.say(format!("Folder sizes {} for this folder, and remembered{again}", if shown { "on" } else { "off" }));
                }
            }
            Action::OpenSettings => {
                self.save_settings();
                self.dialog = Some(Dialog::Settings);
            }
            Action::SettingsChanged => self.settings_changed(ctx),
            Action::ReloadSettings => self.reload_settings(ctx),
            Action::ResetSettings => {
                // Keep what is not a preference: pins, recents, where things were
                // left, the network places and the OneDrive that was set up.
                let keep = self.settings.clone();
                self.settings = Settings {
                    pinned: keep.pinned,
                    recent: keep.recent,
                    last_folder: keep.last_folder,
                    network: keep.network,
                    onedrive_app: keep.onedrive_app,
                    onedrive_account: keep.onedrive_account,
                    ..Settings::default()
                };
                self.start_folder_text.clear();
                self.settings_changed(ctx);
            }
            Action::RevealSettings(folder) => {
                self.save_settings();
                if let Some(path) = self.settings_path.clone() {
                    let target = if folder { path.parent().map(Path::to_path_buf).unwrap_or(path) } else { path };
                    self.launch(target);
                }
            }
            Action::TogglePin(folder) => {
                self.settings.toggle_pin(&folder);
                // A folder pinned on purpose shows even if "Pinned" had been switched off.
                if self.settings.is_pinned(&folder) {
                    self.settings.show_section(crate::settings::SideSection::Pinned, true);
                }
                self.save_settings();
            }
            Action::PinTyped => {
                let folder = platform::normalize_input(&self.pin_text);
                self.pin_text.clear();
                if !folder.as_os_str().is_empty() && !self.settings.is_pinned(&folder) {
                    self.apply(Action::TogglePin(folder), ctx);
                }
            }
            Action::MovePin(folder, up) => {
                self.settings.move_pin(&folder, up);
                self.save_settings();
            }
            Action::SidebarRemove(entry) => {
                self.settings.remove_from_sidebar(&entry);
                self.save_settings();
                self.say("Removed from the sidebar  ·  Settings can bring it back");
            }
            Action::SidebarSection(section, shown) => {
                self.settings.show_section(section, shown);
                self.save_settings();
                if !shown {
                    self.say(format!("“{}” is hidden in the sidebar  ·  Settings can bring it back", section.title()));
                }
            }
            Action::ForgetRecent(folder) => {
                self.settings.forget_recent(folder.as_deref());
                self.save_settings();
            }
            Action::Extract => {
                let tab = self.tab();
                // Inside an archive: the selected items (or all of it) land beside the archive file.
                if let Some((archive, _)) = tab.archive.clone() {
                    let Some(dest) = archive.parent().map(Path::to_path_buf) else { return };
                    let picked = tab.selected_paths();
                    if picked.is_empty() {
                        self.run_op(OpKind::Extract { archives: vec![archive], dest }, ctx);
                    } else {
                        self.transfer(picked, dest, false, ctx);
                    }
                    return;
                }
                let archives: Vec<PathBuf> = tab.selected_paths().into_iter().filter(|p| p.file_name().is_some_and(|n| crate::archive::format_of(&n.to_string_lossy()).is_some())).collect();
                if !archives.is_empty() && !tab.path.as_os_str().is_empty() {
                    let dest = if tab.search.is_some() { archives[0].parent().map(Path::to_path_buf).unwrap_or_else(|| tab.path.clone()) } else { tab.path.clone() };
                    self.run_op(OpKind::Extract { archives, dest }, ctx);
                }
            }
            Action::Compress(format) => {
                let tab = self.tab();
                let sources = tab.selected_paths();
                if sources.is_empty() || tab.path.as_os_str().is_empty() || tab.search.is_some() {
                    return;
                }
                // One item: named after it. Several: named after the folder they are in.
                let stem = if sources.len() == 1 { sources[0].file_stem() } else { tab.path.file_name() };
                let stem = stem.map(|s| s.to_string_lossy().into_owned()).filter(|s| !s.is_empty()).unwrap_or_else(|| "Archive".to_string());
                let ending = crate::archive::PACK_FORMATS.iter().find(|(f, _)| *f == format).map_or(".zip", |(_, ending)| ending);
                let target = ops::unique_name(&tab.path, &format!("{stem}{ending}"), false);
                self.run_op(OpKind::Compress { sources, target }, ctx);
            }
            Action::OpenFileWith(path, opener) => {
                if let Err(e) = platform::open_file_with(&path, opener) {
                    self.complain(e);
                }
            }
            Action::OpenWith(path) => {
                if let Err(e) = platform::open_with(&path) {
                    self.complain(e);
                }
            }
            Action::OpenFolderWith(path, opener) => {
                if let Err(e) = platform::open_folder_with(&path, opener) {
                    self.complain(e);
                }
            }
            Action::TogglePreview => {
                self.settings.preview = !self.settings.preview;
                self.save_settings();
            }
            Action::Undo => match self.undo.pop() {
                Some(step) => {
                    let kind = OpKind::Replay { atoms: step.atoms.clone(), backward: true };
                    self.start_job(kind, Record::Undo(step), ctx);
                }
                None => self.say("Nothing to undo"),
            },
            Action::Redo => match self.redo.pop() {
                Some(step) => {
                    let kind = OpKind::Replay { atoms: step.atoms.clone(), backward: false };
                    self.start_job(kind, Record::Redo(step), ctx);
                }
                None => self.say("Nothing to redo"),
            },
            Action::AnswerClash(choice) => {
                if let Some(Dialog::Clash { job, items, choices, .. }) = self.dialog.take() {
                    // The button decides for everything; rows with their own choice keep it.
                    let reply = choice.map(|all| ops::ClashAnswer {
                        all,
                        each: items.iter().zip(&choices).filter_map(|(item, own)| Some((item.name.clone(), (*own)?))).collect(),
                    });
                    if let Some(job) = self.ops.iter().find(|j| j.id == job) {
                        let _ = job.run.answer.send(reply);
                    }
                }
            }
            Action::DropInto { sources, dest, copy } => self.transfer(sources, dest, !copy, ctx),
            Action::DragOut(paths) => {
                // Items inside an archive or on a server are not files another application could take.
                if self.tab().archive.is_none() && !self.tab().remote {
                    self.drag_out(paths, ctx);
                }
            }
        }
    }

    fn open_onedrive_dialog(&mut self) {
        self.onedrive_text = self.settings.onedrive_app.clone();
        self.dialog = Some(Dialog::OneDrive { focus: true });
    }

    /// Tells the OneDrive code which application ID to use and where this
    /// profile keeps its files.
    fn configure_onedrive(&self) {
        crate::onedrive::configure(&self.settings.onedrive_app, self.onedrive_home.0, self.onedrive_home.1.clone());
    }

    /// Goes to a typed sftp address in the tab on screen. One without a
    /// folder means the home folder, which the server has to be asked for.
    /// With `keep`, the place is also added to the sidebar.
    fn open_remote(&mut self, place: crate::remote::Typed, keep: bool, ctx: &Context) {
        match place {
            crate::remote::Typed::Folder(path) => {
                if keep && !self.settings.network.contains(&path) {
                    self.settings.network.push(path.clone());
                    self.save_settings();
                }
                let hidden = self.settings.show_hidden;
                self.address_edit = None;
                self.tabs[self.active].navigate(path, &mut self.cache, ctx, hidden);
            }
            crate::remote::Typed::Home(host) => {
                self.say(format!("Connecting to {}…", host.authority()));
                let (tab, homes, ctx) = (self.tab().id, self.homes_tx.clone(), ctx.clone());
                std::thread::spawn(move || {
                    let found = crate::remote::home(&host).map_err(|e| e.to_string());
                    let _ = homes.send(Home { tab, found, keep });
                    ctx.request_repaint();
                });
            }
        }
    }

    fn open_tab(&mut self, path: PathBuf, ctx: &Context) {
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        let sort = (self.tab().sort, self.tab().asc);
        let tab = Tab::new(id, path, sort, &mut self.cache, ctx);
        self.tabs.insert(self.active + 1, tab);
        self.active += 1;
        self.address_edit = None;
    }

    fn open_row(&mut self, vi: usize, ctx: &Context) {
        let hidden = self.settings.show_hidden;
        let path = self.tab().entry_path(vi);
        let entry = self.tab().entry(vi);
        let (is_dir, name) = (entry.is_dir(), entry.fname().to_string());
        if is_dir {
            self.tabs[self.active].navigate(path, &mut self.cache, ctx, hidden);
        } else if self.tab().remote {
            if crate::remote::runs_when_opened(&name) {
                self.say(format!("{name} is a program or script, which is not run straight from {}: copy it to this computer first", if crate::onedrive::is(&path) { "OneDrive" } else { "a server" }));
                return;
            }
            // A file on a server: fetched to a temporary place and opened from there.
            self.say(format!("Fetching {name} from {}…", if crate::onedrive::is(&path) { "OneDrive" } else { "the server" }));
            crate::remote::open_item(path, self.notes_tx.clone());
        } else if let Some((archive, folder)) = self.tab().archive.clone() {
            // A file inside an archive: unpacked to a temporary place and opened from there.
            self.say(format!("Opening {name} from the archive…"));
            let inner = crate::arcview::join(&folder, &name);
            self.opened_from_archive = Some((archive.clone(), inner.clone()));
            crate::arcview::open_item(archive, inner, self.notes_tx.clone());
        } else if crate::arcview::can_browse(&name) {
            // An archive opens like a folder.
            self.tabs[self.active].navigate(path, &mut self.cache, ctx, hidden);
        } else {
            self.launch(path);
        }
    }

    /// Continues a drag outside the window as a real OS drag-and-drop, so the
    /// files can be dropped on the desktop, another explorer, an editor...
    /// On Windows this blocks until the user lets go (that is how its drags
    /// work); on Linux the drag carries on in the background.
    fn drag_out(&mut self, paths: Vec<PathBuf>, ctx: &Context) {
        if !platform::start_os_drag(&paths) {
            return;
        }
        self.last_drag_out = Some((paths, Instant::now()));
        if cfg!(windows) {
            // The OS drag loop consumed the mouse release; tell the UI the button is up.
            let none = egui::Modifiers::NONE;
            let up = Event::PointerButton {
                pos: egui::pos2(-10.0, -10.0),
                button: PointerButton::Primary,
                pressed: false,
                modifiers: none,
            };
            self.inject.push_back(Injected { events: vec![up, Event::PointerGone], modifiers: none });
            // The target may have moved the files away.
            self.tab_mut().refresh(ctx);
        }
        ctx.request_repaint();
    }

    /// Opens a file with its default application, off the UI thread (shell
    /// launches can take a noticeable moment).
    fn launch(&mut self, path: PathBuf) {
        let notes = self.notes_tx.clone();
        std::thread::spawn(move || {
            if let Err(e) = platform::open_path(&path) {
                let _ = notes.send(e);
            }
        });
    }

    /// Carries out the rename planned in the bulk-rename dialog as one undoable step.
    fn apply_bulk_rename(&mut self, ctx: &Context) {
        let Some(Dialog::BulkRename { paths, names, pattern, find, replace, .. }) = self.dialog.take() else { return };
        let planned = crate::rename::plan(&names, &pattern, &find, &replace);
        if let Some(problem) = crate::rename::problem(&planned) {
            self.complain(problem);
            return;
        }
        let pairs: Vec<(PathBuf, PathBuf)> = paths
            .iter()
            .zip(&planned)
            .map(|(old, name)| (old.clone(), old.with_file_name(name)))
            .filter(|(old, new)| old != new)
            .collect();
        if pairs.is_empty() {
            return;
        }
        // On Windows, names that differ only in case are the same file.
        let key = |p: &Path| if cfg!(windows) { p.to_string_lossy().to_lowercase() } else { p.to_string_lossy().into_owned() };
        let sources: HashSet<String> = pairs.iter().map(|(old, _)| key(old)).collect();
        if let Some((_, taken)) = pairs.iter().find(|(_, new)| !sources.contains(&key(new)) && std::fs::symlink_metadata(new).is_ok()) {
            self.complain(format!("“{}” already exists here.", platform::display_name(taken)));
            return;
        }
        // If a new name is currently worn by another item being renamed
        // (a.txt -> b.txt while b.txt -> c.txt), go through temporary names.
        let chained = pairs.iter().any(|(_, new)| sources.contains(&key(new)));
        let atoms: Vec<Atom> = if chained {
            let stamp = std::process::id();
            let temps: Vec<PathBuf> = pairs.iter().enumerate().map(|(i, (old, _))| old.with_file_name(format!(".blitz-rename-{stamp}-{i}"))).collect();
            let out = pairs.iter().zip(&temps).map(|((old, _), temp)| Atom::Move(old.clone(), temp.clone()));
            let back = pairs.iter().zip(&temps).map(|((_, new), temp)| Atom::Move(temp.clone(), new.clone()));
            out.chain(back).collect()
        } else {
            pairs.iter().map(|(old, new)| Atom::Move(old.clone(), new.clone())).collect()
        };
        let step = Step::new(format!("rename of {}", history::count(pairs.len())), atoms.clone(), false);
        self.start_job(OpKind::Replay { atoms, backward: false }, Record::Do(step), ctx);
    }

    /// Starts an operation the user asked for; it lands in the undo history.
    fn run_op(&mut self, kind: OpKind, ctx: &Context) {
        let what = match &kind {
            OpKind::Copy { .. } => "copy",
            OpKind::Move { .. } => "move",
            OpKind::Trash { .. } => "delete",
            OpKind::Delete { .. } => "permanent delete",
            OpKind::Extract { .. } | OpKind::ExtractItems { .. } => "extraction",
            OpKind::Compress { .. } => "new archive",
            OpKind::ChangeZip { .. } => "archive change",
            OpKind::Replay { .. } => "change",
            OpKind::Remote(_) => "change on a server",
        };
        self.start_job(kind, Record::New(what), ctx);
    }

    fn start_job(&mut self, kind: OpKind, record: Record, ctx: &Context) {
        let id = self.next_job_id;
        self.next_job_id += 1;
        // With holding switched off in the settings, deletes and replaces are immediate.
        let holding = self.holding.clone().filter(|_| self.settings.hold_minutes > 0);
        let retry = matches!(kind, OpKind::Extract { .. } | OpKind::ExtractItems { .. } | OpKind::ChangeZip { .. }).then(|| kind.clone());
        if let OpKind::ChangeZip { archive, .. } = &kind {
            crate::arcview::forget(archive);
        }
        let run = ops::start(kind, holding, self.settings.verify_copies, ctx.clone());
        let detail = match &run.affects {
            Some(folder) => format!("in {}", platform::display_name(folder)),
            None => String::new(),
        };
        let now = Instant::now();
        self.ops.push(Job { id, run, record, detail, started: now, speed: 0.0, sample: (now, 0), retry });
    }

    fn clipboard(&mut self) -> Option<&mut arboard::Clipboard> {
        if self.clip.is_none() {
            self.clip = arboard::Clipboard::new().ok();
        }
        self.clip.as_mut()
    }

    fn copy_selection(&mut self, cut: bool) {
        let paths = self.tab().selected_paths();
        if paths.is_empty() || self.tab().path.as_os_str().is_empty() {
            return;
        }
        let n = paths.len();
        if self.tab().archive.is_some() || self.tab().remote {
            // Items inside an archive or on a server are not files other apps could paste, and
            // whatever files the system clipboard held must not be pasted instead.
            if let Some(c) = self.clipboard() {
                let _ = c.clear();
            }
            self.os_clip_ok = false;
        } else {
            // Put real files on the system clipboard so other apps can paste them.
            self.os_clip_ok = self.clipboard().is_some_and(|c| c.set().file_list(&paths).is_ok());
        }
        self.local_clip = paths.clone();
        self.cut = if cut { paths.into_iter().collect() } else { HashSet::new() };
        let what = if n == 1 { "1 item".to_string() } else { format!("{} items", fsx::fmt_count(n as u64)) };
        self.say(format!("{what} {}", if cut { "ready to move" } else { "copied" }));
    }

    fn paste(&mut self, ctx: &Context) {
        let tab = self.tab();
        if tab.path.as_os_str().is_empty() || tab.search.is_some() {
            return;
        }
        let dest = tab.path.clone();
        let os_clip_ok = self.os_clip_ok;
        let from_system = self.clipboard().map(|c| c.get().file_list());
        let sources = match from_system {
            Some(Ok(list)) if !list.is_empty() => list,
            // The system clipboard now holds something else; nothing to paste.
            Some(Err(arboard::Error::ContentNotAvailable)) if os_clip_ok => Vec::new(),
            _ => self.local_clip.clone(),
        };
        if sources.is_empty() {
            return;
        }
        let is_move = !self.cut.is_empty() && sources.iter().all(|p| self.cut.contains(p));
        if is_move {
            self.cut.clear();
            self.local_clip.clear();
            if let Some(c) = self.clipboard() {
                let _ = c.clear();
            }
        }
        self.transfer(sources, dest, is_move, ctx);
    }

    /// Copies or moves `sources` into the folder `dest`. This is where items
    /// that live inside an archive are recognised: they are unpacked into
    /// `dest` instead, and items dropped into a zip are added to it.
    fn transfer(&mut self, sources: Vec<PathBuf>, dest: PathBuf, moving: bool, ctx: &Context) {
        if sources.is_empty() {
            return;
        }
        // Everything picked in one go comes from one folder, so the first item tells.
        if crate::remote::is_remote(&sources[0]) || crate::remote::is_remote(&dest) {
            let in_archive = |p: &Path| !crate::remote::is_remote(p) && crate::arcview::locate(p).is_some();
            if in_archive(&dest) || sources[0].parent().is_some_and(in_archive) {
                self.say("Between a server and an archive, copy the items to a folder of this computer first");
                return;
            }
            // Items really move only within one server (or within OneDrive);
            // anywhere else they are copied.
            let within = crate::remote::same_place(&sources[0], &dest);
            self.run_op(OpKind::Remote(crate::remote::Job::Copy { sources, dest, moving: moving && within }), ctx);
            return;
        }
        let from_archive = sources[0].parent().and_then(crate::arcview::locate);
        if let Some((archive, folder)) = crate::arcview::locate(&dest) {
            // Into an archive: possible for a zip, and always a copy.
            if !archive.file_name().is_some_and(|n| crate::archive::can_change(&n.to_string_lossy())) {
                self.say(READ_ONLY_ARCHIVE);
            } else if from_archive.is_some() {
                self.say("Extract the items first: they cannot go from one archive straight into another");
            } else {
                self.run_op(OpKind::ChangeZip { archive, change: crate::archive::Change::Add { sources, folder } }, ctx);
            }
            return;
        }
        if let Some((archive, folder)) = from_archive {
            let here = sources[0].parent();
            let names: Vec<String> = sources.iter().filter(|s| s.parent() == here).filter_map(|s| Some(s.file_name()?.to_string_lossy().into_owned())).collect();
            // Sizes for the progress bar, when the listing is still on screen.
            let shown = self.tabs.iter().find(|t| Some(t.path.as_path()) == here);
            let bytes = shown.map_or(0, |t| t.entries.iter().filter(|e| names.iter().any(|n| **n == *e.name)).map(|e| e.size).sum());
            let inner = names.iter().map(|n| crate::arcview::join(&folder, n)).collect();
            self.run_op(OpKind::ExtractItems { archive, inner, dest, bytes }, ctx);
            return;
        }
        let clash = Clash::Ask;
        self.run_op(if moving { OpKind::Move { sources, dest, clash } } else { OpKind::Copy { sources, dest, clash } }, ctx);
    }

    pub fn can_paste(&self) -> bool {
        !self.local_clip.is_empty() || cfg!(windows)
    }

    fn commit_rename(&mut self, new_name: String, ctx: &Context) {
        let hidden = self.settings.show_hidden;
        let Some(rename) = self.tab_mut().rename.take() else { return };
        let new_name = new_name.trim();
        let old_path = self.tab().path.join(&rename.original);
        let old_name = old_path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if new_name.is_empty() || new_name == old_name {
            return;
        }
        if self.tab().remote {
            if !crate::remote::plain_name(new_name) {
                self.complain("That name contains characters that are not allowed.");
            } else if self.tab().entries.iter().any(|e| *e.name == *new_name) {
                self.complain(format!("“{new_name}” already exists here."));
            } else {
                let to = old_path.with_file_name(new_name);
                self.run_op(OpKind::Remote(crate::remote::Job::Rename { from: old_path, to }), ctx);
            }
            return;
        }
        if let Some((archive, folder)) = self.tab().archive.clone() {
            if new_name.contains(['/', '\\']) || new_name == "." || new_name == ".." {
                self.complain("That name contains characters that are not allowed.");
            } else if self.tab().entries.iter().any(|e| *e.name == *new_name) {
                self.complain(format!("“{new_name}” already exists here."));
            } else {
                let (from, to) = (crate::arcview::join(&folder, &old_name), crate::arcview::join(&folder, new_name));
                self.run_op(OpKind::ChangeZip { archive, change: crate::archive::Change::Rename { from, to } }, ctx);
            }
            return;
        }
        let illegal: &[char] = if cfg!(windows) { &['\\', '/', ':', '*', '?', '"', '<', '>', '|'] } else { &['/'] };
        if new_name.contains(illegal) || new_name == "." || new_name == ".." {
            self.complain("That name contains characters that are not allowed.");
            return;
        }
        let new_path = old_path.with_file_name(new_name);
        let case_only = new_name.to_lowercase() == old_name.to_lowercase();
        if !case_only && std::fs::symlink_metadata(&new_path).is_ok() {
            self.complain(format!("“{new_name}” already exists here."));
            return;
        }
        match std::fs::rename(&old_path, &new_path) {
            Ok(()) => {
                let tab = self.tab_mut();
                tab.apply_rename(&rename.original, new_name, hidden);
                self.remember(Step::new("rename", vec![Atom::Move(old_path, new_path)], false));
                let tab = self.tab_mut();
                if tab.search.is_none() {
                    tab.refresh(ctx);
                }
            }
            Err(e) => self.complain(format!("Could not rename: {e}")),
        }
    }

    fn create_item(&mut self, folder: bool, ctx: &Context) {
        let tab = self.tab();
        if tab.path.as_os_str().is_empty() || tab.search.is_some() {
            self.complain("Open a folder first.");
            return;
        }
        if tab.remote {
            let mut name = "New folder".to_string();
            let mut n = 2;
            while tab.entries.iter().any(|e| *e.name == *name) {
                name = format!("New folder ({n})");
                n += 1;
            }
            let path = tab.path.join(name);
            self.run_op(OpKind::Remote(crate::remote::Job::NewFolder { path }), ctx);
            return;
        }
        if let Some((archive, inner)) = tab.archive.clone() {
            let mut name = "New folder".to_string();
            let mut n = 2;
            while tab.entries.iter().any(|e| *e.name == *name) {
                name = format!("New folder ({n})");
                n += 1;
            }
            self.run_op(OpKind::ChangeZip { archive, change: crate::archive::Change::NewFolder(crate::arcview::join(&inner, &name)) }, ctx);
            return;
        }
        let target = ops::unique_name(&tab.path, if folder { "New folder" } else { "New file.txt" }, false);
        let result = if folder {
            std::fs::create_dir(&target)
        } else {
            std::fs::OpenOptions::new().write(true).create_new(true).open(&target).map(|_| ())
        };
        match result {
            Ok(()) => {
                let name = target.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let tab = self.tab_mut();
                tab.select_when_loaded(vec![name], true);
                self.remember(Step::new("new item", vec![Atom::Create(target)], false));
                let tab = self.tab_mut();
                tab.refresh(ctx);
            }
            Err(e) => self.complain(format!("Could not create it: {e}")),
        }
    }

    fn open_properties(&mut self, ctx: &Context) {
        let tab = self.tab();
        let mut paths = tab.selected_paths();
        if paths.is_empty() {
            if tab.path.as_os_str().is_empty() {
                return;
            }
            paths.push(tab.path.clone());
        }
        let mut rows: Vec<(&'static str, String)> = Vec::new();
        let (title, has_dirs);
        if paths.len() == 1 {
            let p = &paths[0];
            let md = std::fs::metadata(p).or_else(|_| std::fs::symlink_metadata(p));
            let name = platform::display_name(p);
            title = name.clone();
            has_dirs = md.as_ref().map(|m| m.is_dir()).unwrap_or(false);
            rows.push(("Name", name));
            let kind = if has_dirs {
                "File folder".to_string()
            } else {
                let e = fsx::Entry::new(p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(), 0, 0, 0);
                fsx::type_name(&e).into_owned()
            };
            rows.push(("Type", kind));
            if let Some(parent) = p.parent().filter(|x| !x.as_os_str().is_empty()) {
                rows.push(("Location", parent.to_string_lossy().into_owned()));
            }
            if let Ok(md) = &md {
                rows.push(("Modified", fsx::fmt_time(loader::unix_mtime(md))));
                if let Ok(created) = md.created() {
                    if let Ok(d) = created.duration_since(std::time::UNIX_EPOCH) {
                        rows.push(("Created", fsx::fmt_time(d.as_secs() as i64)));
                    }
                }
                if md.permissions().readonly() {
                    rows.push(("Attributes", "Read-only".to_string()));
                }
            }
        } else {
            title = format!("{} items", fsx::fmt_count(paths.len() as u64));
            has_dirs = true;
            rows.push(("Location", tab.path.to_string_lossy().into_owned()));
        }
        let job = loader::measure(paths, ctx.clone());
        self.dialog = Some(Dialog::Properties(Props { title, rows, has_dirs, job }));
    }

    // ------------------------------------------------------------------
    // Self-test support (`--screenshot`)
    // ------------------------------------------------------------------

    fn busy(&self) -> bool {
        // An operation waiting for an answer in a dialog does not count: the script has to answer it.
        // A script has to be able to answer a clash dialog, and to pause a running operation.
        let paused = self.ops.iter().any(|job| job.run.progress.paused.load(Ordering::Relaxed));
        let wants_pause = matches!(self.hooks.first(), Some(Hook::Do(name)) if name == "pause");
        let working = !self.ops.is_empty() && !matches!(self.dialog, Some(Dialog::Clash { .. })) && !paused && !wants_pause;
        // Nor does a folder that cannot load until a question from ssh is answered.
        let loading = self.tab().loading && !matches!(self.dialog, Some(Dialog::Ask { .. }));
        loading || working || !self.inject.is_empty() || self.pending_shot.is_some()
    }

    fn run_hooks(&mut self, ctx: &Context) {
        if self.hooks.is_empty() {
            return;
        }
        ctx.request_repaint();
        if self.busy() {
            return;
        }
        // Scripted clicks arrive a frame apart; leave a gap so separate steps are separate clicks.
        if matches!(self.hooks.first(), Some(Hook::Click { .. })) {
            // (a third click within 0.6 s of the first would count as a triple-click)
            if self.last_scripted_click.elapsed() < Duration::from_millis(750) {
                return;
            }
            self.last_scripted_click = Instant::now();
        }
        let hidden = self.settings.show_hidden;
        let hook = self.hooks.remove(0);
        let frame = |events: Vec<Event>, modifiers: egui::Modifiers| Injected { events, modifiers };
        match hook {
            Hook::Click { pos, button, modifiers, count } => {
                self.inject.push_back(frame(vec![Event::PointerMoved(pos)], modifiers));
                for _ in 0..count {
                    for pressed in [true, false] {
                        let ev = Event::PointerButton { pos, button, pressed, modifiers };
                        self.inject.push_back(frame(vec![ev], modifiers));
                    }
                }
                self.inject.push_back(frame(Vec::new(), Default::default()));
            }
            Hook::Scroll(pos, lines) => {
                let none = egui::Modifiers::NONE;
                self.inject.push_back(frame(vec![Event::PointerMoved(pos)], none));
                self.inject.push_back(frame(vec![Event::MouseWheel { unit: egui::MouseWheelUnit::Line, delta: egui::vec2(0.0, -lines), modifiers: none }], none));
                self.inject.push_back(frame(Vec::new(), none));
            }
            Hook::Pointer { pos, pressed } => {
                let none = egui::Modifiers::NONE;
                let event = match pressed {
                    Some(pressed) => Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: none },
                    None => Event::PointerMoved(pos),
                };
                self.inject.push_back(frame(vec![Event::PointerMoved(pos)], none));
                self.inject.push_back(frame(vec![event], none));
                self.inject.push_back(frame(Vec::new(), none));
            }
            Hook::Drag(from, to) => {
                let none = egui::Modifiers::NONE;
                let button = PointerButton::Primary;
                self.inject.push_back(frame(vec![Event::PointerMoved(from)], none));
                self.inject.push_back(frame(vec![Event::PointerButton { pos: from, button, pressed: true, modifiers: none }], none));
                for k in 1..=4 {
                    self.inject.push_back(frame(vec![Event::PointerMoved(from + (to - from) * (k as f32 / 4.0))], none));
                }
                self.inject.push_back(frame(vec![Event::PointerButton { pos: to, button, pressed: false, modifiers: none }], none));
                self.inject.push_back(frame(Vec::new(), none));
            }
            Hook::Key(modifiers, key) => {
                // Mirror what the windowing layer does with the clipboard keys.
                let events = |pressed: bool| -> Vec<Event> {
                    let plain = Event::Key { key, physical_key: None, pressed, repeat: false, modifiers };
                    match key {
                        Key::C if modifiers.command => if pressed { vec![Event::Copy] } else { vec![plain] },
                        Key::X if modifiers.command => if pressed { vec![Event::Cut] } else { vec![plain] },
                        Key::V if modifiers.command => if pressed { Vec::new() } else { vec![plain] },
                        _ => vec![plain],
                    }
                };
                self.inject.push_back(frame(events(true), modifiers));
                self.inject.push_back(frame(events(false), modifiers));
                self.inject.push_back(frame(Vec::new(), Default::default()));
            }
            Hook::Type(text) => {
                self.inject.push_back(frame(vec![Event::Text(text)], Default::default()));
                self.inject.push_back(frame(Vec::new(), Default::default()));
            }
            Hook::Wait(frames) => {
                for _ in 0..frames {
                    self.inject.push_back(frame(Vec::new(), Default::default()));
                }
            }
            Hook::Shot(path) => {
                self.pending_shot = Some(path);
                ctx.send_viewport_cmd(ViewportCommand::Screenshot(egui::UserData::default()));
            }
            Hook::Select(n) => {
                let tab = self.tab_mut();
                if !tab.view.is_empty() {
                    tab.select_span(0, n.saturating_sub(1), false);
                    tab.focus = Some(n.saturating_sub(1).min(tab.view.len() - 1));
                }
            }
            Hook::Filter(text) => {
                let tab = self.tab_mut();
                tab.filter = text;
                tab.refilter(hidden);
            }
            Hook::Deep => self.apply(Action::DeepSearch(false), ctx),
            Hook::Props => self.apply(Action::Properties, ctx),
            Hook::Rename => self.apply(Action::Rename, ctx),
            Hook::Hidden => self.apply(Action::ToggleHidden, ctx),
            Hook::Do(name) => {
                let action = match name.as_str() {
                    "compress" => Some(Action::Compress(crate::archive::Format::Zip)),
                    "compress-tgz" => Some(Action::Compress(crate::archive::Format::TarGz)),
                    "compress-7z" => Some(Action::Compress(crate::archive::Format::SevenZ)),
                    "extract" => Some(Action::Extract),
                    "pin" => self.tab().single_selected().map(|vi| Action::TogglePin(self.tab().entry_path(vi))),
                    "preview" => Some(Action::TogglePreview),
                    "settings" => Some(Action::OpenSettings),
                    "search-inside" => Some(Action::DeepSearch(true)),
                    "pause" | "resume" => self.ops.first().map(|job| Action::PauseOp(job.id())),
                    "network" => Some(Action::AddNetwork),
                    "onedrive" => Some(Action::OneDrive),
                    "onedrive-sign-in" => Some(Action::OneDriveSignIn),
                    "everywhere" => Some(Action::SearchEverywhere),
                    _ => None,
                };
                if let Some(action) = action {
                    self.apply(action, ctx);
                }
            }
            Hook::Resize(w, h) => {
                ctx.send_viewport_cmd(ViewportCommand::InnerSize(egui::vec2(w, h)));
                for _ in 0..10 {
                    self.inject.push_back(frame(Vec::new(), Default::default()));
                }
            }
        }
    }

    fn screenshot_tick(&mut self, ctx: &Context) {
        let image = ctx.input(|i| {
            i.events.iter().find_map(|e| match e {
                Event::Screenshot { image, .. } => Some(image.clone()),
                _ => None,
            })
        });
        // A screenshot requested by a scripted step.
        if self.pending_shot.is_some() {
            ctx.request_repaint();
            if let (Some(image), Some(path)) = (&image, self.pending_shot.clone()) {
                self.pending_shot = None;
                if let Err(e) = save_png(&path, image) {
                    eprintln!("screenshot failed: {e}");
                }
            }
            return;
        }
        // The final screenshot: taken once everything has settled, then exit.
        let idle = self.hooks.is_empty() && !self.busy();
        let Some(shot) = &mut self.shot else { return };
        ctx.request_repaint();
        shot.settle = if idle { shot.settle + 1 } else { 0 };
        if shot.settle >= 40 && !shot.requested {
            shot.requested = true;
            ctx.send_viewport_cmd(ViewportCommand::Screenshot(egui::UserData::default()));
        }
        if let (Some(image), true) = (image, shot.requested) {
            if let Err(e) = save_png(&shot.path, &image) {
                eprintln!("screenshot failed: {e}");
            }
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
    }
}

/// Creates this run's holding area: a private folder where replaced and
/// permanently deleted items wait so that undo can still reach them. It only
/// helps for files on the same drive as the user's profile; elsewhere a
/// permanent delete is immediately final. Leftovers from runs that crashed
/// are cleared out once they are a day old.
fn prepare_holding(scratch_profile: bool) -> Option<PathBuf> {
    let base = match settings::portable_home("blitz").filter(|_| !scratch_profile) {
        // Self-contained: the holding area is in Blitz's own folder too, so it
        // covers the drive that folder is on.
        Some(home) => home.join("data").join("held"),
        None => dirs::data_local_dir()?.join(if scratch_profile { "blitz-scratch" } else { "blitz" }).join("held"),
    };
    let mine = base.join(std::process::id().to_string());
    std::fs::create_dir_all(&mine).ok()?;
    let keep = mine.clone();
    std::thread::spawn(move || {
        let Ok(entries) = std::fs::read_dir(&base) else { return };
        for entry in entries.flatten() {
            let stale = entry
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|age| age > Duration::from_secs(24 * 3600));
            if stale && entry.path() != keep {
                let _ = std::fs::remove_dir_all(entry.path());
            }
        }
    });
    Some(mine)
}

fn save_png(path: &std::path::Path, image: &egui::ColorImage) -> Result<(), Box<dyn std::error::Error>> {
    let file = std::io::BufWriter::new(std::fs::File::create(path)?);
    let mut encoder = png::Encoder::new(file, image.size[0] as u32, image.size[1] as u32);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header()?;
    writer.write_image_data(image.as_raw())?;
    Ok(())
}

/// Owns the file-system watcher on its own thread, so that pointing it at a
/// slow (network / WSL) folder can never stall a frame.
fn spawn_watcher(dirty: Arc<AtomicBool>, index: Index, index_stale: Arc<AtomicBool>, ctx: Context) -> Sender<Option<PathBuf>> {
    use notify::event::{ModifyKind, RenameMode};
    use notify::{EventKind, RecursiveMode, Watcher};
    let (tx, rx) = channel::<Option<PathBuf>>();
    std::thread::Builder::new()
        .name("watcher".into())
        .spawn(move || {
            // Each change costs the index a pass over its entries, so a flood of
            // them (a big copy landing in this folder) is not followed one by
            // one: the index is marked stale and scanned again when next used.
            let mut burst = (Instant::now(), 0u32);
            let handler = move |res: notify::Result<notify::Event>| {
                if let Ok(ev) = res {
                    if !matches!(ev.kind, EventKind::Access(_)) {
                        dirty.store(true, Ordering::Relaxed);
                        ctx.request_repaint();
                    }
                    // Keep the whole-computer index in step with what happens in the folders on screen.
                    if burst.0.elapsed() > Duration::from_secs(2) {
                        burst = (Instant::now(), 0);
                    }
                    burst.1 += 1;
                    if burst.1 > 40 {
                        index_stale.store(true, Ordering::Relaxed);
                    } else if index.built() {
                        let (gone, new): (&[PathBuf], &[PathBuf]) = match ev.kind {
                            EventKind::Create(_) | EventKind::Modify(ModifyKind::Name(RenameMode::To)) => (&[], &ev.paths),
                            EventKind::Remove(_) | EventKind::Modify(ModifyKind::Name(RenameMode::From)) => (&ev.paths, &[]),
                            EventKind::Modify(ModifyKind::Name(RenameMode::Both)) if ev.paths.len() == 2 => (&ev.paths[..1], &ev.paths[1..]),
                            _ => (&[], &[]),
                        };
                        for path in gone {
                            index.note_removed(path);
                        }
                        for path in new {
                            index.note_created(path, path.is_dir());
                        }
                    }
                }
            };
            let Ok(mut watcher) = notify::recommended_watcher(handler) else { return };
            let mut current: Option<PathBuf> = None;
            while let Ok(mut want) = rx.recv() {
                while let Ok(newer) = rx.try_recv() {
                    want = newer;
                }
                if let Some(old) = current.take() {
                    let _ = watcher.unwatch(&old);
                }
                if let Some(path) = want {
                    if watcher.watch(&path, RecursiveMode::NonRecursive).is_ok() {
                        current = Some(path);
                    }
                }
            }
        })
        .ok();
    tx
}

impl eframe::App for App {
    /// Called by the framework every 30 seconds and on exit.
    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        if self.persist {
            self.save_settings();
            storage.set_string(history::STORAGE_KEY, history::to_text(&self.undo, &self.redo));
        }
    }

    /// Panel sizes and the like are stored by the UI library itself.
    fn persist_egui_memory(&self) -> bool {
        self.persist
    }

    /// Closing the app makes held deletes final.
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        if let Some(holding) = &self.holding {
            let _ = std::fs::remove_dir_all(holding);
        }
    }

    fn raw_input_hook(&mut self, _ctx: &Context, raw: &mut egui::RawInput) {
        // During a scripted self-test the real mouse must not interfere.
        if self.selftest {
            raw.events.retain(|e| {
                !matches!(
                    e,
                    Event::PointerMoved(_) | Event::PointerButton { .. } | Event::PointerGone | Event::MouseMoved(_)
                )
            });
        }
        if let Some(injected) = self.inject.pop_front() {
            raw.modifiers = injected.modifiers;
            raw.events.extend(injected.events);
        }
    }

    fn update(&mut self, ctx: &Context, _frame: &mut eframe::Frame) {
        let mut actions: Vec<Action> = Vec::new();
        self.poll(ctx);
        self.run_hooks(ctx);
        self.keyboard(ctx, &mut actions);

        let pal = Pal::of(ctx, self.settings.accent);
        view::draw(self, ctx, &pal, &mut actions);

        for action in actions {
            self.apply(action, ctx);
        }

        // Keyboard focus only ever belongs to our text fields; everything
        // else is driven by the shortcuts above.
        if let Some(id) = ctx.memory(|m| m.focused()) {
            if !is_text_id(id) {
                ctx.memory_mut(|m| m.surrender_focus(id));
            }
        }

        let title = format!("{} - Blitz", self.tab().title());
        if title != self.last_title {
            ctx.send_viewport_cmd(ViewportCommand::Title(title.clone()));
            self.last_title = title;
        }
        self.screenshot_tick(ctx);
    }
}
