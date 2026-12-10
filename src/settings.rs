//! Everything the user can configure, kept in one plain-text file that is
//! safe to edit by hand:
//!
//! * Windows: `%APPDATA%\blitz\settings.conf`
//! * Linux:   `~/.config/blitz/settings.conf`
//! * or, when a `settings.conf` lies next to the program file, that one
//!   (and then everything else Blitz saves goes into `data` beside it)
//!
//! The file is `key = value` lines with `#` comments. Unknown keys and bad
//! values are ignored, so a typo never stops the app from starting. The
//! in-app settings screen (Ctrl+,) edits the same file.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU8, Ordering};

use crate::fsx::SortKey;

pub const ICON_MIN: f32 = 48.0;
pub const ICON_MAX: f32 = 256.0;
/// Folders remembered under "Recent" in the sidebar.
pub const MAX_RECENT: usize = 8;

/// Accent colours offered in the settings screen (any `#rrggbb` works in the file).
pub const ACCENTS: [(&str, [u8; 3]); 7] = [
    ("Blue", [0x3B, 0x82, 0xF6]),
    ("Teal", [0x14, 0xA3, 0x9A]),
    ("Green", [0x3F, 0xA3, 0x4D]),
    ("Amber", [0xD9, 0x8E, 0x04]),
    ("Red", [0xE0, 0x4F, 0x4F]),
    ("Pink", [0xD9, 0x46, 0x8C]),
    ("Purple", [0x8B, 0x5C, 0xF6]),
];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ViewMode {
    Details,
    Icons,
    /// Tiles sized by how much space each item takes.
    Map,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ThemeChoice {
    System,
    Light,
    Dark,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Density {
    Compact,
    Normal,
    Roomy,
}

impl Density {
    /// Height of one row in the details view.
    pub fn row_height(self) -> f32 {
        match self {
            Density::Compact => 22.0,
            Density::Normal => 26.0,
            Density::Roomy => 32.0,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DateStyle {
    /// 2026-12-31 14:05
    Iso,
    /// 31/12/2026 14:05
    DayFirst,
    /// 12/31/2026 2:05 PM
    MonthFirst,
}

/// The date style is read from many places while drawing, so the current
/// choice is mirrored here.
static DATE_STYLE: AtomicU8 = AtomicU8::new(0);

impl DateStyle {
    pub fn pattern(self) -> &'static str {
        match self {
            DateStyle::Iso => "%Y-%m-%d  %H:%M",
            DateStyle::DayFirst => "%d/%m/%Y  %H:%M",
            DateStyle::MonthFirst => "%m/%d/%Y  %I:%M %p",
        }
    }

    pub fn make_current(self) {
        DATE_STYLE.store(self as u8, Ordering::Relaxed);
    }

    pub fn current() -> DateStyle {
        match DATE_STYLE.load(Ordering::Relaxed) {
            1 => DateStyle::DayFirst,
            2 => DateStyle::MonthFirst,
            _ => DateStyle::Iso,
        }
    }
}

/// The groups of entries in the sidebar, in the order they are shown.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SideSection {
    /// Home, Desktop, Documents and the other folders every account has.
    Places,
    Pinned,
    Drives,
    /// The other system on the same machine: WSL distros on Windows, the Windows drives inside WSL.
    Extra,
    Cloud,
    Recent,
    Network,
}

impl SideSection {
    pub const ALL: [SideSection; 7] =
        [SideSection::Places, SideSection::Pinned, SideSection::Drives, SideSection::Extra, SideSection::Cloud, SideSection::Recent, SideSection::Network];

    /// The name used in the settings file.
    pub fn id(self) -> &'static str {
        match self {
            SideSection::Places => "places",
            SideSection::Pinned => "pinned",
            SideSection::Drives => "drives",
            SideSection::Extra => "other_system",
            SideSection::Cloud => "cloud",
            SideSection::Recent => "recent",
            SideSection::Network => "network",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            SideSection::Places => "Places",
            SideSection::Pinned => "Pinned",
            SideSection::Drives => {
                if cfg!(windows) {
                    "Drives"
                } else {
                    "Devices"
                }
            }
            SideSection::Extra => {
                if cfg!(windows) {
                    "Linux (WSL)"
                } else {
                    "Windows"
                }
            }
            SideSection::Cloud => "Cloud",
            SideSection::Recent => "Recent",
            SideSection::Network => "Network",
        }
    }
}

/// How "This PC" (whose path is empty) is written in the settings file.
const THIS_PC: &str = "this_pc";

#[derive(Clone, PartialEq, Debug)]
pub enum StartIn {
    Home,
    /// Wherever the last window was when it closed.
    Last,
    Folder(PathBuf),
}

#[derive(Clone, PartialEq, Debug)]
pub struct Settings {
    // ---- look ----
    pub theme: ThemeChoice,
    pub accent: [u8; 3],
    pub density: Density,
    /// Size of the whole interface, 1.0 = normal.
    pub zoom: f32,
    pub date: DateStyle,
    /// Show each file type's own icon from the system (Windows).
    pub system_icons: bool,

    // ---- behaviour ----
    pub start: StartIn,
    pub show_hidden: bool,
    /// Ask before sending things to the recycle bin.
    pub confirm_recycle: bool,
    /// Minutes a permanent delete can still be undone; 0 erases at once.
    pub hold_minutes: u32,
    /// Read every copied file back and compare it with its original.
    pub verify_copies: bool,
    /// Keep the index of the whole computer in a file between runs.
    pub keep_index: bool,
    /// A second launch opens a tab in the window that is already running.
    pub single_instance: bool,
    /// Work out and show the total size of folders (reads every subfolder).
    pub folder_sizes: bool,
    /// Folders with their own choice about folder sizes, whatever `folder_sizes`
    /// says: true shows them there, false does not. Only that folder, not the ones inside it.
    pub folder_size_rules: Vec<(PathBuf, bool)>,
    pub keys: crate::keys::Keymap,

    // ---- how things were left ----
    pub view: ViewMode,
    pub icon_size: f32,
    /// Widths of the Date, Type and Size columns.
    pub col_w: [f32; 3],
    pub sort: SortKey,
    pub asc: bool,
    pub preview: bool,
    /// Two folders side by side.
    pub split: bool,
    pub last_folder: Option<PathBuf>,
    pub pinned: Vec<PathBuf>,
    pub recent: Vec<PathBuf>,
    /// Network places added by the user (shown in the sidebar).
    pub network: Vec<PathBuf>,
    /// The application ID Blitz presents itself to Microsoft with, for
    /// OneDrive. Not a secret: it only names the program.
    pub onedrive_app: String,
    /// Whose OneDrive is signed in to, by name; empty when nobody is. The
    /// sign-in itself is never written here (see onedrive.rs).
    pub onedrive_account: String,

    // ---- what the sidebar shows ----
    /// Sections of the sidebar that are switched off.
    pub side_sections_off: Vec<SideSection>,
    /// Entries the sidebar finds by itself (Music, a drive, a WSL distro...)
    /// that were removed from it. The empty path is "This PC".
    pub side_removed: Vec<PathBuf>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            theme: ThemeChoice::System,
            accent: ACCENTS[0].1,
            density: Density::Normal,
            zoom: 1.0,
            date: DateStyle::Iso,
            system_icons: true,
            start: StartIn::Home,
            show_hidden: false,
            confirm_recycle: false,
            hold_minutes: 10,
            verify_copies: false,
            keep_index: true,
            single_instance: true,
            folder_sizes: false,
            folder_size_rules: Vec::new(),
            keys: crate::keys::Keymap::default(),
            view: ViewMode::Details,
            icon_size: 96.0,
            col_w: [150.0, 150.0, 90.0],
            sort: SortKey::Name,
            asc: true,
            preview: false,
            split: false,
            last_folder: None,
            pinned: Vec::new(),
            recent: Vec::new(),
            network: Vec::new(),
            onedrive_app: String::new(),
            onedrive_account: String::new(),
            side_sections_off: Vec::new(),
            side_removed: Vec::new(),
        }
    }
}

fn parse_color(text: &str) -> Option<[u8; 3]> {
    let hex = text.trim().trim_start_matches('#');
    if hex.len() != 6 || !hex.is_ascii() {
        return None;
    }
    let byte = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).ok();
    Some([byte(0)?, byte(2)?, byte(4)?])
}

fn yes(value: &str) -> bool {
    matches!(value.to_ascii_lowercase().as_str(), "true" | "yes" | "on" | "1")
}

/// The folder of the program file, when Blitz is set up to keep everything it
/// saves beside itself: that is the case whenever a `settings.conf` lies next
/// to the program. Such a folder can be moved or copied as a whole.
pub fn portable_dir() -> Option<PathBuf> {
    static DIR: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    DIR.get_or_init(|| {
        let dir = std::env::current_exe().ok()?.parent()?.to_path_buf();
        dir.join("settings.conf").is_file().then_some(dir)
    })
    .clone()
}

/// Where `profile` keeps its files inside a self-contained folder: the
/// settings file directly in it, everything else under `data`. Scripted runs
/// that save get a folder of their own, and scratch runs save nothing.
fn home_in(dir: &std::path::Path, profile: &str) -> Option<PathBuf> {
    match profile {
        "blitz" => Some(dir.to_path_buf()),
        "blitz-selftest" => Some(dir.join("selftest")),
        _ => None,
    }
}

/// The self-contained folder of `profile`, if Blitz runs from one.
pub fn portable_home(profile: &str) -> Option<PathBuf> {
    home_in(&portable_dir()?, profile)
}

/// Where the index of the whole computer is kept between runs: with the
/// settings when Blitz is carried around in a folder, else among the files
/// the system treats as disposable (it is large, and can always be made again).
pub fn index_file(profile: &str) -> Option<PathBuf> {
    if let Some(home) = portable_home(profile) {
        return Some(home.join("index.bin"));
    }
    Some(dirs::cache_dir()?.join(profile).join("index.bin"))
}

impl Settings {
    /// Where the file lives for a profile name ("blitz" for normal use).
    pub fn file_path(profile: &str) -> Option<PathBuf> {
        if let Some(home) = portable_home(profile) {
            return Some(home.join("settings.conf"));
        }
        Some(dirs::config_dir()?.join(profile).join("settings.conf"))
    }

    pub fn load(path: &std::path::Path) -> Option<Settings> {
        std::fs::read_to_string(path).ok().map(|text| Settings::parse(&text))
    }

    pub fn save(&self, path: &std::path::Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(path, self.to_text())
    }

    /// Reads settings, keeping the default for anything missing or malformed.
    pub fn parse(text: &str) -> Self {
        let mut s = Settings::default();
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else { continue };
            let value = value.trim();
            match key.trim() {
                "theme" => {
                    s.theme = match value {
                        "light" => ThemeChoice::Light,
                        "dark" => ThemeChoice::Dark,
                        _ => ThemeChoice::System,
                    }
                }
                "accent" => {
                    let named = ACCENTS.iter().find(|(name, _)| name.eq_ignore_ascii_case(value)).map(|a| a.1);
                    if let Some(color) = named.or_else(|| parse_color(value)) {
                        s.accent = color;
                    }
                }
                "row_height" => {
                    s.density = match value {
                        "compact" => Density::Compact,
                        "roomy" => Density::Roomy,
                        _ => Density::Normal,
                    }
                }
                "interface_size" => {
                    if let Ok(percent) = value.trim_end_matches('%').trim().parse::<f32>() {
                        s.zoom = (percent / 100.0).clamp(0.7, 2.0);
                    }
                }
                "date_format" => {
                    s.date = match value {
                        "day_first" => DateStyle::DayFirst,
                        "month_first" => DateStyle::MonthFirst,
                        _ => DateStyle::Iso,
                    }
                }
                "system_icons" => s.system_icons = yes(value),
                "start_in" => {
                    s.start = match value {
                        "home" | "" => StartIn::Home,
                        "last" => StartIn::Last,
                        folder => StartIn::Folder(PathBuf::from(folder)),
                    }
                }
                "show_hidden" => s.show_hidden = yes(value),
                "confirm_recycle" => s.confirm_recycle = yes(value),
                "undo_permanent_delete_minutes" => {
                    if let Ok(v) = value.parse::<u32>() {
                        s.hold_minutes = v.min(24 * 60);
                    }
                }
                "verify_copies" => s.verify_copies = yes(value),
                "keep_index" => s.keep_index = yes(value),
                "single_window" => s.single_instance = yes(value),
                "view" => {
                    s.view = match value {
                        "icons" => ViewMode::Icons,
                        "map" => ViewMode::Map,
                        _ => ViewMode::Details,
                    }
                }
                "folder_sizes" => s.folder_sizes = yes(value),
                "sizes_on" | "sizes_off" if !value.is_empty() => s.set_sizes_in(std::path::Path::new(value), key.trim() == "sizes_on"),
                "two_panes" => s.split = yes(value),
                "network" if !value.is_empty() => s.network.push(PathBuf::from(value)),
                "onedrive_app" => s.onedrive_app = value.to_string(),
                "onedrive_account" => s.onedrive_account = value.to_string(),
                "sidebar_hide_section" => {
                    if let Some(section) = SideSection::ALL.iter().copied().find(|section| section.id() == value) {
                        s.show_section(section, false);
                    }
                }
                "sidebar_remove" if !value.is_empty() => s.remove_from_sidebar(std::path::Path::new(if value == THIS_PC { "" } else { value })),
                key if key.starts_with("key.") => s.keys.apply(&key[4..], value),
                "icon_size" => {
                    if let Ok(v) = value.parse::<f32>() {
                        s.icon_size = v.clamp(ICON_MIN, ICON_MAX);
                    }
                }
                "columns" => {
                    let w: Vec<f32> = value.split(',').filter_map(|x| x.trim().parse().ok()).collect();
                    if let [a, b, c] = w[..] {
                        s.col_w = [a.clamp(60.0, 420.0), b.clamp(60.0, 420.0), c.clamp(60.0, 420.0)];
                    }
                }
                "sort" => {
                    s.sort = match value {
                        "modified" => SortKey::Modified,
                        "type" => SortKey::Type,
                        "size" => SortKey::Size,
                        _ => SortKey::Name,
                    }
                }
                "ascending" => s.asc = yes(value),
                "preview_pane" => s.preview = yes(value),
                "last_folder" if !value.is_empty() => s.last_folder = Some(PathBuf::from(value)),
                "pin" if !value.is_empty() => s.pinned.push(PathBuf::from(value)),
                "recent" if !value.is_empty() && s.recent.len() < MAX_RECENT => s.recent.push(PathBuf::from(value)),
                _ => {}
            }
        }
        s
    }

    pub fn to_text(&self) -> String {
        let on = |b: bool| if b { "yes" } else { "no" };
        let accent = ACCENTS
            .iter()
            .find(|(_, c)| *c == self.accent)
            .map(|(name, _)| name.to_ascii_lowercase())
            .unwrap_or_else(|| format!("#{:02x}{:02x}{:02x}", self.accent[0], self.accent[1], self.accent[2]));
        let start = match &self.start {
            StartIn::Home => "home".to_string(),
            StartIn::Last => "last".to_string(),
            StartIn::Folder(p) => crate::platform::path_text(p),
        };
        let sort = match self.sort {
            SortKey::Name => "name",
            SortKey::Modified => "modified",
            SortKey::Type => "type",
            SortKey::Size => "size",
        };
        let mut out = String::from("# Blitz settings. Edit by hand or from the settings screen (Ctrl+,).
# Lines starting with # are notes. Changes made here load the next time Blitz starts.

");
        let mut put = |comment: &str, key: &str, value: String| {
            if !comment.is_empty() {
                out.push_str(&format!("# {comment}\n"));
            }
            out.push_str(&format!("{key} = {value}\n"));
        };
        put("system, light or dark", "theme", match self.theme {
            ThemeChoice::System => "system".into(),
            ThemeChoice::Light => "light".into(),
            ThemeChoice::Dark => "dark".into(),
        });
        put("blue, teal, green, amber, red, pink, purple, or any colour as #rrggbb", "accent", accent);
        put("compact, normal or roomy", "row_height", match self.density {
            Density::Compact => "compact".into(),
            Density::Normal => "normal".into(),
            Density::Roomy => "roomy".into(),
        });
        put("size of the whole interface in percent (70 to 200)", "interface_size", format!("{:.0}", self.zoom * 100.0));
        put("iso (2026-12-31), day_first (31/12/2026) or month_first (12/31/2026)", "date_format", match self.date {
            DateStyle::Iso => "iso".into(),
            DateStyle::DayFirst => "day_first".into(),
            DateStyle::MonthFirst => "month_first".into(),
        });
        put("show each file type's own icon, as the system has it", "system_icons", on(self.system_icons).into());
        put("home, last (where you left off) or a folder path", "start_in", start);
        put("", "show_hidden", on(self.show_hidden).into());
        put("ask before sending items to the recycle bin", "confirm_recycle", on(self.confirm_recycle).into());
        put("how long Shift+Delete can still be undone; 0 erases immediately", "undo_permanent_delete_minutes", self.hold_minutes.to_string());
        put("read every copied file back and compare it with the original (copies take about twice as long)", "verify_copies", on(self.verify_copies).into());
        put("keep the list of file names for searching the whole computer between runs", "keep_index", on(self.keep_index).into());
        put("opening a folder again adds a tab to the running window", "single_window", on(self.single_instance).into());
        put("show the total size of folders (reads every subfolder; slower)", "folder_sizes", on(self.folder_sizes).into());
        out.push_str("\n# --- remembered automatically; edit if you like ---\n");
        let mut put = |key: &str, value: String| out.push_str(&format!("{key} = {value}\n"));
        put("view", match self.view { ViewMode::Icons => "icons".into(), ViewMode::Map => "map".into(), ViewMode::Details => "details".into() });
        put("two_panes", on(self.split).into());
        put("icon_size", format!("{:.0}", self.icon_size));
        put("columns", format!("{:.0},{:.0},{:.0}", self.col_w[0], self.col_w[1], self.col_w[2]));
        put("sort", sort.into());
        put("ascending", on(self.asc).into());
        put("preview_pane", on(self.preview).into());
        if let Some(last) = &self.last_folder {
            put("last_folder", crate::platform::path_text(last));
        }
        for p in &self.pinned {
            put("pin", crate::platform::path_text(p));
        }
        for p in &self.recent {
            put("recent", crate::platform::path_text(p));
        }
        for p in &self.network {
            put("network", crate::platform::path_text(p));
        }
        if !self.onedrive_app.is_empty() {
            put("onedrive_app", self.onedrive_app.clone());
        }
        if !self.onedrive_account.is_empty() {
            put("onedrive_account", self.onedrive_account.clone());
        }
        for (folder, shown) in &self.folder_size_rules {
            put(if *shown { "sizes_on" } else { "sizes_off" }, folder.to_string_lossy().into_owned());
        }
        if !self.side_sections_off.is_empty() || !self.side_removed.is_empty() {
            out.push_str("\n# --- sidebar: sections switched off (places, pinned, drives, other_system, cloud, recent, network) and entries removed ---\n");
            for section in &self.side_sections_off {
                out.push_str(&format!("sidebar_hide_section = {}\n", section.id()));
            }
            for entry in &self.side_removed {
                let text = if entry.as_os_str().is_empty() { THIS_PC.to_string() } else { entry.to_string_lossy().into_owned() };
                out.push_str(&format!("sidebar_remove = {text}\n"));
            }
        }
        let changed_keys = self.keys.changed_lines();
        if !changed_keys.is_empty() {
            out.push_str("\n# --- keyboard shortcuts changed from the defaults (key.<command> = Ctrl+Shift+N, F5 ...) ---\n");
            for (key, value) in changed_keys {
                out.push_str(&format!("{key} = {value}\n"));
            }
        }
        out
    }

    /// Notes a visited folder for the "Recent" list.
    pub fn visited(&mut self, folder: &std::path::Path) {
        if folder.as_os_str().is_empty() {
            return;
        }
        self.recent.retain(|p| p != folder);
        self.recent.insert(0, folder.to_path_buf());
        self.recent.truncate(MAX_RECENT);
    }

    pub fn is_pinned(&self, folder: &std::path::Path) -> bool {
        self.pinned.iter().any(|p| p == folder)
    }

    /// Whether the Size column is filled in for the folders listed in `folder`.
    pub fn sizes_shown_in(&self, folder: &std::path::Path) -> bool {
        self.folder_size_rules.iter().find(|(f, _)| f == folder).map_or(self.folder_sizes, |(_, shown)| *shown)
    }

    /// Remembers a choice for one folder; it holds until changed there again.
    pub fn set_sizes_in(&mut self, folder: &std::path::Path, shown: bool) {
        self.folder_size_rules.retain(|(f, _)| f != folder);
        if !folder.as_os_str().is_empty() {
            self.folder_size_rules.push((folder.to_path_buf(), shown));
        }
    }

    pub fn toggle_pin(&mut self, folder: &std::path::Path) {
        if self.is_pinned(folder) {
            self.pinned.retain(|p| p != folder);
        } else if !folder.as_os_str().is_empty() {
            self.pinned.push(folder.to_path_buf());
        }
    }

    /// Moves a pinned folder one place up or down its list (the ends stay put).
    pub fn move_pin(&mut self, folder: &std::path::Path, up: bool) {
        let Some(at) = self.pinned.iter().position(|p| p == folder) else { return };
        let to = if up { at.checked_sub(1) } else { Some(at + 1).filter(|&next| next < self.pinned.len()) };
        if let Some(to) = to {
            self.pinned.swap(at, to);
        }
    }

    /// Drops one folder from "Recent", or all of them. A folder comes back when it is visited again.
    pub fn forget_recent(&mut self, folder: Option<&std::path::Path>) {
        match folder {
            Some(folder) => self.recent.retain(|p| p != folder),
            None => self.recent.clear(),
        }
    }

    pub fn section_shown(&self, section: SideSection) -> bool {
        !self.side_sections_off.contains(&section)
    }

    pub fn show_section(&mut self, section: SideSection, shown: bool) {
        self.side_sections_off.retain(|s| *s != section);
        if !shown {
            self.side_sections_off.push(section);
        }
    }

    /// Whether an entry the sidebar finds by itself was removed from it.
    pub fn removed_from_sidebar(&self, entry: &std::path::Path) -> bool {
        self.side_removed.iter().any(|p| p == entry)
    }

    pub fn remove_from_sidebar(&mut self, entry: &std::path::Path) {
        if !self.removed_from_sidebar(entry) {
            self.side_removed.push(entry.to_path_buf());
        }
    }

    /// Puts one removed entry back, or all of them.
    pub fn restore_to_sidebar(&mut self, entry: Option<&std::path::Path>) {
        match entry {
            Some(entry) => self.side_removed.retain(|p| p != entry),
            None => self.side_removed.clear(),
        }
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn self_contained_folder() {
        let dir = std::path::Path::new("/apps/Blitz");
        assert_eq!(home_in(dir, "blitz"), Some(dir.to_path_buf()));
        // Scripted runs never share the real settings, and scratch runs save nothing.
        assert_eq!(home_in(dir, "blitz-selftest"), Some(dir.join("selftest")));
        assert_eq!(home_in(dir, "blitz-scratch"), None);
    }

    #[test]
    fn folder_sizes_per_folder() {
        use std::path::Path;
        let (big, photos, other) = (Path::new("/data/big"), Path::new("/data/photos"), Path::new("/data/other"));
        let mut s = Settings::default();
        assert!(!s.sizes_shown_in(photos));

        // Switched on for one folder: only that folder, not the ones inside it.
        s.set_sizes_in(photos, true);
        assert!(s.sizes_shown_in(photos) && !s.sizes_shown_in(other) && !s.sizes_shown_in(&photos.join("2026")));

        // A folder's own choice outlives a change of the general setting, both ways.
        s.set_sizes_in(big, false);
        s.folder_sizes = true;
        assert!(s.sizes_shown_in(other) && s.sizes_shown_in(photos) && !s.sizes_shown_in(big));

        // Changing one's mind replaces the choice instead of piling up lines.
        s.set_sizes_in(big, true);
        assert!(s.sizes_shown_in(big));
        assert_eq!(s.folder_size_rules.len(), 2);

        // And it is what the settings file brings back.
        let back = Settings::parse(&s.to_text());
        assert_eq!(back.folder_size_rules, s.folder_size_rules);
    }

    #[test]
    fn round_trip() {
        let s = Settings {
            theme: ThemeChoice::Dark,
            accent: [0x12, 0xAB, 0xEF],
            density: Density::Roomy,
            zoom: 1.25,
            date: DateStyle::DayFirst,
            system_icons: false,
            start: StartIn::Folder(PathBuf::from("/data/work")),
            show_hidden: true,
            confirm_recycle: true,
            hold_minutes: 3,
            verify_copies: true,
            keep_index: false,
            single_instance: false,
            folder_sizes: true,
            folder_size_rules: vec![(PathBuf::from("/data/big"), false), (PathBuf::from("/data/photos"), true)],
            keys: {
                let mut k = crate::keys::Keymap::default();
                k.apply("rename", "Ctrl+T");
                k
            },
            view: ViewMode::Map,
            icon_size: 128.0,
            col_w: [120.0, 200.0, 75.0],
            sort: SortKey::Size,
            asc: false,
            preview: true,
            split: true,
            last_folder: Some(PathBuf::from("/tmp/x y")),
            pinned: vec![PathBuf::from("/a b/c"), PathBuf::from("/d")],
            recent: vec![PathBuf::from("/r1")],
            network: vec![PathBuf::from("//server/share"), PathBuf::from("sftp://me@box/srv/data").join("deeper"), crate::onedrive::root(), crate::onedrive::path_of("/Documents/Tax 2025")],
            onedrive_app: "1a2b3c4d-0000-0000-0000-123456789abc".to_string(),
            onedrive_account: "Test Person".to_string(),
            side_sections_off: vec![SideSection::Recent, SideSection::Extra],
            side_removed: vec![PathBuf::from("/home/me/Music"), PathBuf::new()],
        };
        assert_eq!(Settings::parse(&s.to_text()), s);
    }

    #[test]
    fn sidebar_choices() {
        use std::path::Path;
        let mut s = Settings::default();
        assert!(SideSection::ALL.iter().all(|&section| s.section_shown(section)));

        // Sections switch off and back on without piling up lines.
        s.show_section(SideSection::Cloud, false);
        s.show_section(SideSection::Cloud, false);
        assert!(!s.section_shown(SideSection::Cloud) && s.section_shown(SideSection::Drives));
        assert_eq!(s.side_sections_off.len(), 1);
        s.show_section(SideSection::Cloud, true);
        assert!(s.section_shown(SideSection::Cloud) && s.side_sections_off.is_empty());

        // Removing an entry twice keeps one line; "This PC" (the empty path) can go too.
        let music = Path::new("/home/me/Music");
        s.remove_from_sidebar(music);
        s.remove_from_sidebar(music);
        s.remove_from_sidebar(Path::new(""));
        assert!(s.removed_from_sidebar(music) && s.removed_from_sidebar(Path::new("")));
        assert_eq!(s.side_removed.len(), 2);
        assert_eq!(Settings::parse(&s.to_text()).side_removed, s.side_removed);
        s.restore_to_sidebar(Some(music));
        assert!(!s.removed_from_sidebar(music) && s.removed_from_sidebar(Path::new("")));
        s.restore_to_sidebar(None);
        assert!(s.side_removed.is_empty());

        // Pins move one place at a time and stop at the ends.
        for folder in ["/a", "/b", "/c"] {
            s.toggle_pin(Path::new(folder));
        }
        s.move_pin(Path::new("/c"), true);
        s.move_pin(Path::new("/a"), true);
        s.move_pin(Path::new("/b"), false);
        s.move_pin(Path::new("/nowhere"), true);
        assert_eq!(s.pinned, [PathBuf::from("/a"), PathBuf::from("/c"), PathBuf::from("/b")]);

        // Recent folders can be dropped one by one or all together.
        for folder in ["/r1", "/r2", "/r3"] {
            s.visited(Path::new(folder));
        }
        s.forget_recent(Some(Path::new("/r2")));
        assert_eq!(s.recent, [PathBuf::from("/r3"), PathBuf::from("/r1")]);
        s.forget_recent(None);
        assert!(s.recent.is_empty());
    }

    #[test]
    fn tolerates_garbage_and_hand_edits() {
        let s = Settings::parse("nonsense\n# a comment\ncolumns=1,2\nicon_size=99999\n view = icons \nsort=???\naccent = TEAL\ninterface_size = 120%\nstart_in = last\n");
        assert_eq!(s.col_w, Settings::default().col_w);
        assert_eq!(s.icon_size, ICON_MAX);
        assert_eq!(s.view, ViewMode::Icons);
        assert_eq!(s.sort, SortKey::Name);
        assert_eq!(s.accent, ACCENTS[1].1);
        assert_eq!(s.zoom, 1.2);
        assert_eq!(s.start, StartIn::Last);
    }

    #[test]
    fn pins_and_recents() {
        let mut s = Settings::default();
        s.toggle_pin(std::path::Path::new("/a"));
        s.toggle_pin(std::path::Path::new("/b"));
        s.toggle_pin(std::path::Path::new("/a"));
        assert_eq!(s.pinned, [PathBuf::from("/b")]);
        for i in 0..12 {
            s.visited(std::path::Path::new(&format!("/f{i}")));
        }
        s.visited(std::path::Path::new("/f5"));
        assert_eq!(s.recent.len(), MAX_RECENT);
        assert_eq!(s.recent[0], PathBuf::from("/f5"));
        assert_eq!(s.recent.iter().filter(|p| p.ends_with("f5")).count(), 1);
    }
}
