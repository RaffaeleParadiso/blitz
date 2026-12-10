//! What a Linux desktop knows about files: which type a file is, which icon
//! the icon theme has for that type, and which installed programs open it.
//!
//! All of it is plain text under a few well-known folders, laid down by the
//! freedesktop.org conventions that GNOME, KDE and the others share: the
//! type database (`mime/globs2`), icon themes (`icons/<theme>/index.theme`),
//! program entries (`applications/*.desktop`) and the user's choices
//! (`mimeapps.list`). [`Desktop::load`] reads them once; after that every
//! question is answered from memory, except finding an icon's file, which
//! looks into the theme folders and is meant for a background thread.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// A program that can be offered for opening something.
pub struct App {
    /// The name of its entry file, "org.gnome.gedit.desktop".
    pub id: String,
    pub name: String,
    /// The command line as the entry gives it, with its placeholders.
    exec: String,
    /// The file types it says it opens.
    types: Vec<String>,
}

/// One folder of an icon theme that holds icons of one size.
struct IconDir {
    path: String,
    size: u32,
    scalable: bool,
}

struct Theme {
    /// The folders it lives in (a theme can be spread over several places).
    homes: Vec<PathBuf>,
    dirs: Vec<IconDir>,
    inherits: Vec<String>,
}

pub struct Desktop {
    /// File name endings ("py", "tar.gz") and the type they stand for.
    by_ending: HashMap<String, (u32, String)>,
    /// Whole file names ("makefile") and their type.
    by_name: HashMap<String, (u32, String)>,
    /// The icon a type falls back to ("text/x-python" -> "text-x-script").
    generic_icon: HashMap<String, String>,
    /// The broader types a type is a kind of ("text/x-python" -> "text/plain").
    parents: HashMap<String, Vec<String>>,
    pub apps: Vec<App>,
    /// The user's (or the desktop's) preferred programs per type, as ids.
    preferred: HashMap<String, Vec<String>>,
    /// Programs the user has taken off a type.
    removed: HashSet<(String, String)>,
    /// The folders that hold icon themes.
    icon_homes: Vec<PathBuf>,
    theme: String,
    themes: Mutex<HashMap<String, Option<std::sync::Arc<Theme>>>>,
}

/// The lines of a "key=value" file by group: `[Group]` starts one. Keys with
/// a language tag ("Name[de]") are left out; the interface is English.
fn groups(text: &str) -> HashMap<String, HashMap<String, String>> {
    let mut all: HashMap<String, HashMap<String, String>> = HashMap::new();
    let mut current = String::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|rest| rest.strip_suffix(']')) {
            current = name.to_string();
            continue;
        }
        let Some((key, value)) = line.split_once('=') else { continue };
        let key = key.trim();
        if key.contains('[') {
            continue;
        }
        all.entry(current.clone()).or_default().entry(key.to_string()).or_insert_with(|| value.trim().to_string());
    }
    all
}

/// A ';'-separated list, as these files write them.
fn list(value: &str) -> Vec<String> {
    value.split(';').map(str::trim).filter(|part| !part.is_empty()).map(str::to_string).collect()
}

/// Undoes the escapes of a text value: "\s" is a space, "\\" a backslash.
/// Any other backslash stays, for the command line rules to deal with.
fn unescape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('s') => out.push(' '),
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('\\') => out.push('\\'),
            Some(other) => out.extend(['\\', other]),
            None => out.push('\\'),
        }
    }
    out
}

/// Splits a command line the way program entries write it: words separated
/// by spaces, double quotes around a word with spaces, a backslash inside
/// quotes to take the next character as it is.
fn words(command: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut word = String::new();
    let mut started = false;
    let mut quoted = false;
    let mut chars = command.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                quoted = !quoted;
                started = true;
            }
            '\\' if quoted => {
                if let Some(next) = chars.next() {
                    word.push(next);
                }
            }
            ' ' | '\t' if !quoted => {
                if started {
                    out.push(std::mem::take(&mut word));
                    started = false;
                }
            }
            c => {
                word.push(c);
                started = true;
            }
        }
    }
    if started {
        out.push(word);
    }
    out
}

/// The command that opens `path` with a program whose entry says `exec`.
/// "%f", "%F", "%u" and "%U" stand for the file; without any of them the
/// file goes at the end. The other placeholders say nothing we have.
pub fn command_line(exec: &str, path: &Path) -> Vec<String> {
    let file = path.to_string_lossy().into_owned();
    let mut placed = false;
    let mut out = Vec::new();
    for word in words(&unescape(exec)) {
        if matches!(word.as_str(), "%f" | "%F" | "%u" | "%U") {
            out.push(file.clone());
            placed = true;
            continue;
        }
        if matches!(word.as_str(), "%i" | "%c" | "%k") {
            continue;
        }
        let mut text = String::with_capacity(word.len());
        let mut chars = word.chars();
        while let Some(c) = chars.next() {
            if c != '%' {
                text.push(c);
                continue;
            }
            match chars.next() {
                Some('%') => text.push('%'),
                Some('f' | 'F' | 'u' | 'U') => {
                    text.push_str(&file);
                    placed = true;
                }
                _ => {}
            }
        }
        out.push(text);
    }
    if !placed && !out.is_empty() {
        out.push(file);
    }
    out
}

impl Desktop {
    /// Reads what the desktop knows. `data` are the shared data folders, the
    /// user's own first (`~/.local/share`, `/usr/share`, ...); `config` the
    /// settings folders (`~/.config`, `/etc/xdg`); `theme` the icon theme in
    /// use, when the caller knows it better than the settings files do.
    pub fn load(data: &[PathBuf], config: &[PathBuf], theme: Option<String>) -> Desktop {
        let mut desktop = Desktop {
            by_ending: HashMap::new(),
            by_name: HashMap::new(),
            generic_icon: HashMap::new(),
            parents: HashMap::new(),
            apps: Vec::new(),
            preferred: HashMap::new(),
            removed: HashSet::new(),
            icon_homes: Vec::new(),
            theme: String::new(),
            themes: Mutex::new(HashMap::new()),
        };
        for dir in data {
            desktop.read_types(&dir.join("mime"));
        }
        let mut seen = HashSet::new();
        for dir in data {
            desktop.read_apps(&dir.join("applications"), &mut seen);
        }
        desktop.apps.sort_by_cached_key(|app| app.name.to_lowercase());
        // The user's choices first, then what the desktop and the distribution suggest.
        let beside_apps: Vec<PathBuf> = data.iter().map(|d| d.join("applications")).collect();
        for dir in config.iter().chain(&beside_apps) {
            for file in ["mimeapps.list", "defaults.list"] {
                if let Ok(text) = std::fs::read_to_string(dir.join(file)) {
                    desktop.read_choices(&text);
                }
            }
        }
        if let Some(home) = data.first().and_then(|d| d.parent()).and_then(Path::parent) {
            desktop.icon_homes.push(home.join(".icons"));
        }
        desktop.icon_homes.extend(data.iter().map(|d| d.join("icons")));
        desktop.theme = theme.or_else(|| configured_theme(config)).unwrap_or_else(|| "Adwaita".to_string());
        desktop
    }

    fn read_types(&mut self, mime: &Path) {
        // "50:text/x-python:*.py": weight, type, pattern. Only the two plain
        // shapes are taken, an ending and a whole name; they cover all but a
        // handful of the thousand-odd lines.
        if let Ok(text) = std::fs::read_to_string(mime.join("globs2")) {
            for line in text.lines().filter(|line| !line.starts_with('#')) {
                let mut parts = line.splitn(4, ':');
                let (Some(weight), Some(kind), Some(pattern)) = (parts.next(), parts.next(), parts.next()) else { continue };
                let weight = weight.parse().unwrap_or(50);
                let (table, key) = match pattern.strip_prefix("*.") {
                    Some(ending) => (&mut self.by_ending, ending),
                    None => (&mut self.by_name, pattern),
                };
                if key.is_empty() || key.contains(['*', '?', '[']) {
                    continue;
                }
                let slot = table.entry(key.to_lowercase()).or_insert((0, String::new()));
                // The heavier rule wins; among equals the folder read first, which is the user's.
                if weight > slot.0 {
                    *slot = (weight, kind.to_string());
                }
            }
        }
        if let Ok(text) = std::fs::read_to_string(mime.join("generic-icons")) {
            for (kind, icon) in text.lines().filter_map(|line| line.split_once(':')) {
                self.generic_icon.entry(kind.to_string()).or_insert_with(|| icon.trim().to_string());
            }
        }
        if let Ok(text) = std::fs::read_to_string(mime.join("subclasses")) {
            for (kind, parent) in text.lines().filter_map(|line| line.split_once(' ')) {
                let parents = self.parents.entry(kind.to_string()).or_default();
                if !parents.iter().any(|p| p == parent.trim()) {
                    parents.push(parent.trim().to_string());
                }
            }
        }
    }

    fn read_apps(&mut self, folder: &Path, seen: &mut HashSet<String>) {
        let Ok(files) = std::fs::read_dir(folder) else { return };
        for file in files.flatten() {
            let id = file.file_name().to_string_lossy().into_owned();
            // An entry in a folder read earlier (the user's) stands in for
            // one of the same name further down, even when it only hides it.
            if !id.ends_with(".desktop") || !seen.insert(id.clone()) {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(file.path()) else { continue };
            let mut all = groups(&text);
            let Some(entry) = all.remove("Desktop Entry") else { continue };
            let get = |key: &str| entry.get(key).map(String::as_str).unwrap_or("");
            // A program that wants a terminal would need one started for it; left out.
            if get("Type") != "Application" || get("Hidden") == "true" || get("Terminal") == "true" || get("Exec").is_empty() {
                continue;
            }
            if !get("TryExec").is_empty() && !on_path(get("TryExec")) {
                continue;
            }
            let name = if get("Name").is_empty() { id.trim_end_matches(".desktop").to_string() } else { unescape(get("Name")) };
            self.apps.push(App { id, name, exec: get("Exec").to_string(), types: list(get("MimeType")) });
        }
    }

    fn read_choices(&mut self, text: &str) {
        let all = groups(text);
        for group in ["Default Applications", "Added Associations"] {
            for (kind, ids) in all.get(group).into_iter().flatten() {
                let known = self.preferred.entry(kind.clone()).or_default();
                for id in list(ids) {
                    if !known.contains(&id) {
                        known.push(id);
                    }
                }
            }
        }
        for (kind, ids) in all.get("Removed Associations").into_iter().flatten() {
            self.removed.extend(list(ids).into_iter().map(|id| (kind.clone(), id)));
        }
    }

    /// The type of a file, going by its name alone: "text/x-python".
    pub fn type_of(&self, name: &str) -> Option<&str> {
        let name = name.to_lowercase();
        if let Some((_, kind)) = self.by_name.get(&name) {
            return Some(kind);
        }
        // The longest ending wins: "tar.gz" before "gz".
        name.match_indices('.').find_map(|(dot, _)| self.by_ending.get(&name[dot + 1..])).map(|(_, kind)| kind.as_str())
    }

    /// `kind` and the broader types it is a kind of, nearest first.
    fn with_parents(&self, kind: &str) -> Vec<String> {
        let mut all = vec![kind.to_string()];
        let mut at = 0;
        while at < all.len() {
            let mut next: Vec<String> = self.parents.get(&all[at]).cloned().unwrap_or_default();
            // Every kind of text can be opened as plain text.
            if all[at].starts_with("text/") && all[at] != "text/plain" {
                next.push("text/plain".to_string());
            }
            for parent in next {
                if !all.contains(&parent) {
                    all.push(parent);
                }
            }
            at += 1;
        }
        all
    }

    /// The programs that open files of this type, as places in `apps`: the
    /// preferred ones first, then the rest by name.
    pub fn apps_for(&self, kind: &str) -> Vec<usize> {
        let kinds = self.with_parents(kind);
        let mut out: Vec<usize> = Vec::new();
        let allowed = |app: &App| !kinds.iter().any(|kind| self.removed.contains(&(kind.clone(), app.id.clone())));
        for kind in &kinds {
            for id in self.preferred.get(kind).into_iter().flatten() {
                if let Some(index) = self.apps.iter().position(|app| app.id == *id)
                    && !out.contains(&index)
                    && allowed(&self.apps[index])
                {
                    out.push(index);
                }
            }
        }
        for kind in &kinds {
            for (index, app) in self.apps.iter().enumerate() {
                if app.types.contains(kind) && !out.contains(&index) && allowed(app) {
                    out.push(index);
                }
            }
        }
        out
    }

    /// The programs offered for a file with this name.
    pub fn apps_for_file(&self, name: &str) -> Vec<usize> {
        self.type_of(name).map_or_else(Vec::new, |kind| self.apps_for(kind))
    }

    /// The command that opens `path` with the program at `index` of `apps`.
    pub fn command(&self, index: usize, path: &Path) -> Option<Vec<String>> {
        let app = self.apps.get(index)?;
        Some(command_line(&app.exec, path)).filter(|command| !command.is_empty())
    }

    /// The names an icon theme may have the icon of this type under, best first.
    fn icon_names(&self, kind: &str) -> Vec<String> {
        let mut names = vec![kind.replace('/', "-")];
        if let Some(generic) = self.generic_icon.get(kind) {
            names.push(generic.clone());
        }
        if let Some((media, _)) = kind.split_once('/') {
            names.push(format!("{media}-x-generic"));
        }
        names.push("unknown".to_string());
        names.dedup();
        names
    }

    fn theme(&self, name: &str) -> Option<std::sync::Arc<Theme>> {
        let mut themes = self.themes.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(known) = themes.get(name) {
            return known.clone();
        }
        let homes: Vec<PathBuf> = self.icon_homes.iter().map(|home| home.join(name)).filter(|dir| dir.is_dir()).collect();
        let index = homes.iter().find_map(|home| std::fs::read_to_string(home.join("index.theme")).ok());
        let theme = index.map(|text| {
            let all = groups(&text);
            let main = all.get("Icon Theme");
            let value = |key: &str| main.and_then(|m| m.get(key)).map(String::as_str).unwrap_or("");
            let mut dirs = Vec::new();
            for path in value("Directories").split(',').map(str::trim).filter(|p| !p.is_empty()) {
                let Some(group) = all.get(path) else { continue };
                // Folders drawn for screens of double density hold the same pictures twice the size.
                if group.get("Scale").is_some_and(|scale| scale != "1") {
                    continue;
                }
                let size = group.get("Size").and_then(|s| s.parse().ok()).unwrap_or(48);
                dirs.push(IconDir { path: path.to_string(), size, scalable: group.get("Type").is_some_and(|t| t == "Scalable") });
            }
            std::sync::Arc::new(Theme { homes, dirs, inherits: value("Inherits").split(',').map(str::trim).filter(|p| !p.is_empty()).map(str::to_string).collect() })
        });
        themes.insert(name.to_string(), theme.clone());
        theme
    }

    /// The themes to look through, in order: the one in use, the ones it
    /// builds on, then a few that are often installed, in case the theme in
    /// use could not be made out or lacks a picture.
    fn theme_chain(&self) -> Vec<std::sync::Arc<Theme>> {
        let mut names = vec![self.theme.clone()];
        let mut chain = Vec::new();
        let mut at = 0;
        while at < names.len() {
            if let Some(theme) = self.theme(&names[at]) {
                for parent in &theme.inherits {
                    if !names.contains(parent) {
                        names.push(parent.clone());
                    }
                }
                chain.push(theme);
            }
            at += 1;
            if at == names.len() {
                for fallback in ["Adwaita", "breeze", "Yaru", "Papirus", "elementary", "gnome", "oxygen", "hicolor"] {
                    if !names.iter().any(|n| n == fallback) {
                        names.push(fallback.to_string());
                    }
                }
            }
        }
        chain
    }

    /// The file holding the icon for files with this name, as close to `px`
    /// pixels as the theme has it. Looks into the theme's folders, so not
    /// for the thread that draws.
    pub fn icon_file(&self, name: &str, px: u32) -> Option<PathBuf> {
        let kind = self.type_of(name)?;
        let chain = self.theme_chain();
        for icon in self.icon_names(kind) {
            for theme in &chain {
                // A drawing fits any size; among pictures, the smallest that
                // is large enough, or else the largest there is.
                let mut best: Option<(u64, PathBuf)> = None;
                for dir in &theme.dirs {
                    let fit = if dir.scalable {
                        0
                    } else if dir.size >= px {
                        1 + u64::from(dir.size - px)
                    } else {
                        1_000_000 + u64::from(px - dir.size)
                    };
                    if best.as_ref().is_some_and(|(known, _)| *known <= fit) {
                        continue;
                    }
                    for home in &theme.homes {
                        let found = ["svg", "png"].iter().map(|ext| home.join(&dir.path).join(format!("{icon}.{ext}"))).find(|file| file.is_file());
                        if let Some(file) = found {
                            best = Some((fit, file));
                            break;
                        }
                    }
                }
                if let Some((_, file)) = best {
                    return Some(file);
                }
            }
        }
        None
    }
}

/// The icon theme the desktop is set to, as its settings files have it.
fn configured_theme(config: &[PathBuf]) -> Option<String> {
    for dir in config {
        for file in ["gtk-4.0/settings.ini", "gtk-3.0/settings.ini"] {
            let Ok(text) = std::fs::read_to_string(dir.join(file)) else { continue };
            if let Some(theme) = groups(&text).get("Settings").and_then(|s| s.get("gtk-icon-theme-name")) {
                return Some(theme.trim_matches('"').to_string());
            }
        }
        if let Ok(text) = std::fs::read_to_string(dir.join("kdeglobals"))
            && let Some(theme) = groups(&text).get("Icons").and_then(|s| s.get("Theme"))
        {
            return Some(theme.clone());
        }
    }
    None
}

/// Whether a program of this name (or at this path) can be started.
fn on_path(program: &str) -> bool {
    if program.contains('/') {
        return Path::new(program).is_file();
    }
    std::env::var_os("PATH").is_some_and(|path| std::env::split_paths(&path).any(|dir| dir.join(program).is_file()))
}

/// The desktop of the computer this runs on.
#[cfg(unix)]
pub fn system() -> Desktop {
    let home = dirs::home_dir().unwrap_or_default();
    let from_env = |name: &str| std::env::var_os(name).filter(|value| !value.is_empty());
    let mut data = vec![from_env("XDG_DATA_HOME").map_or_else(|| home.join(".local/share"), PathBuf::from)];
    match from_env("XDG_DATA_DIRS") {
        Some(dirs) => data.extend(std::env::split_paths(&dirs)),
        None => data.extend([PathBuf::from("/usr/local/share"), PathBuf::from("/usr/share")]),
    }
    // Where programs installed as Flatpaks and snaps put their entries.
    for extra in [home.join(".local/share/flatpak/exports/share"), PathBuf::from("/var/lib/flatpak/exports/share"), PathBuf::from("/var/lib/snapd/desktop")] {
        if !data.contains(&extra) {
            data.push(extra);
        }
    }
    let mut config = vec![from_env("XDG_CONFIG_HOME").map_or_else(|| home.join(".config"), PathBuf::from)];
    match from_env("XDG_CONFIG_DIRS") {
        Some(dirs) => config.extend(std::env::split_paths(&dirs)),
        None => config.push(PathBuf::from("/etc/xdg")),
    }
    // GNOME keeps the theme in its settings store, not in a file.
    let asked = std::process::Command::new("gsettings").args(["get", "org.gnome.desktop.interface", "icon-theme"]).stdin(std::process::Stdio::null()).stderr(std::process::Stdio::null()).output();
    let theme = asked.ok().filter(|out| out.status.success()).map(|out| String::from_utf8_lossy(&out.stdout).trim().trim_matches('\'').to_string()).filter(|theme| !theme.is_empty());
    Desktop::load(&data, &config, theme)
}

/// Draws the icon in `file` (a picture or a drawing) at about `px` pixels.
#[cfg(unix)]
pub fn draw_icon(file: &Path, px: u32) -> Option<eframe::egui::ColorImage> {
    use eframe::egui::ColorImage;
    let px = px.clamp(16, 512);
    if file.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("svg")) {
        use resvg::{tiny_skia, usvg};
        let data = std::fs::read(file).ok()?;
        let tree = usvg::Tree::from_data(&data, &usvg::Options::default(), &usvg::Resolvers::default()).ok()?;
        let size = tree.size();
        let scale = px as f32 / size.width().max(size.height()).max(1.0);
        let (width, height) = ((size.width() * scale).round().max(1.0) as u32, (size.height() * scale).round().max(1.0) as u32);
        let mut pixmap = tiny_skia::Pixmap::new(width, height)?;
        resvg::render(&tree, tiny_skia::Transform::from_scale(scale, scale), &mut pixmap.as_mut());
        return Some(ColorImage::from_rgba_premultiplied([width as usize, height as usize], pixmap.data()));
    }
    let image = image::open(file).ok()?;
    let image = if image.width().max(image.height()) > px * 2 { image.thumbnail(px, px) } else { image };
    let rgba = image.to_rgba8();
    Some(ColorImage::from_rgba_unmultiplied([rgba.width() as usize, rgba.height() as usize], rgba.as_raw()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn put(root: &Path, file: &str, text: &str) {
        let path = root.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    /// A small made-up desktop: the user's folders and the system's.
    fn made_up(tag: &str) -> (PathBuf, Desktop) {
        let root = std::env::temp_dir().join(format!("blitz-xdg-{}-{tag}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let (user, sys, config) = (root.join("home/.local/share"), root.join("usr/share"), root.join("home/.config"));
        put(&sys, "mime/globs2", "# comment\n50:text/x-python:*.py\n50:text/plain:*.txt\n50:application/gzip:*.gz\n60:application/x-compressed-tar:*.tar.gz\n50:text/x-makefile:makefile\n50:image/png:*.png\n50:application/x-odd:*.o[dx]d\n40:text/x-other:*.py\n");
        put(&sys, "mime/generic-icons", "text/x-python:text-x-script\napplication/x-compressed-tar:package-x-generic\n");
        put(&sys, "mime/subclasses", "text/x-python application/x-executable\n");
        put(&sys, "applications/editor.desktop", "[Desktop Entry]\nType=Application\nName=Editor\nName[de]=Bearbeiter\nExec=editor --new-window %F\nMimeType=text/plain;\n\n[Desktop Action other]\nName=Other\nExec=editor --other\n");
        put(&sys, "applications/pycharm.desktop", "[Desktop Entry]\nType=Application\nName=PyCharm\nExec=\"/opt/py charm/bin/charm\" %f\nMimeType=text/x-python;\n");
        put(&sys, "applications/viewer.desktop", "[Desktop Entry]\nType=Application\nName=Viewer\nExec=viewer\nMimeType=image/png;text/plain;\n");
        put(&sys, "applications/shell.desktop", "[Desktop Entry]\nType=Application\nName=Shell tool\nExec=tool %f\nTerminal=true\nMimeType=text/plain;\n");
        put(&sys, "applications/gone.desktop", "[Desktop Entry]\nType=Application\nName=Gone\nExec=gone %f\nMimeType=text/plain;\n");
        put(&sys, "applications/files.desktop", "[Desktop Entry]\nType=Application\nName=Files\nExec=files %U\nMimeType=inode/directory;\n");
        // The user hid one program, prefers the viewer for text, and took the editor off Python files.
        put(&user, "applications/gone.desktop", "[Desktop Entry]\nType=Application\nName=Gone\nExec=gone\nHidden=true\n");
        put(&config, "mimeapps.list", "[Default Applications]\ntext/plain=viewer.desktop;\n\n[Removed Associations]\ntext/x-python=editor.desktop;\n");
        put(&config, "gtk-3.0/settings.ini", "[Settings]\ngtk-icon-theme-name=Fancy\n");
        put(&sys, "icons/Fancy/index.theme", "[Icon Theme]\nName=Fancy\nInherits=Plain\nDirectories=16x16/mimetypes,48x48/mimetypes,48x48@2/mimetypes,scalable/mimetypes\n\n[16x16/mimetypes]\nSize=16\nType=Fixed\n\n[48x48/mimetypes]\nSize=48\nType=Fixed\n\n[48x48@2/mimetypes]\nSize=48\nScale=2\nType=Fixed\n\n[scalable/mimetypes]\nSize=64\nType=Scalable\n");
        put(&sys, "icons/Plain/index.theme", "[Icon Theme]\nName=Plain\nDirectories=32x32/mimetypes\n\n[32x32/mimetypes]\nSize=32\nType=Fixed\n");
        for icon in ["icons/Fancy/16x16/mimetypes/text-x-python.png", "icons/Fancy/48x48/mimetypes/text-x-python.png", "icons/Fancy/48x48@2/mimetypes/text-x-python.png", "icons/Fancy/scalable/mimetypes/image-x-generic.svg", "icons/Plain/32x32/mimetypes/text-x-generic.png", "icons/Plain/32x32/mimetypes/package-x-generic.png"] {
            put(&sys, icon, "");
        }
        let desktop = Desktop::load(&[user, sys], &[config], None);
        (root, desktop)
    }

    #[test]
    fn file_types_by_name() {
        let (root, desktop) = made_up("types");
        assert_eq!(desktop.type_of("script.py"), Some("text/x-python"));
        assert_eq!(desktop.type_of("Notes.TXT"), Some("text/plain"));
        assert_eq!(desktop.type_of("backup.tar.gz"), Some("application/x-compressed-tar"));
        assert_eq!(desktop.type_of("log.gz"), Some("application/gzip"));
        assert_eq!(desktop.type_of("Makefile"), Some("text/x-makefile"));
        assert_eq!(desktop.type_of("no ending"), None);
        assert_eq!(desktop.type_of("a.unknown"), None);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn programs_for_a_file() {
        let (root, desktop) = made_up("apps");
        let names = |file: &str| desktop.apps_for_file(file).into_iter().map(|i| desktop.apps[i].name.as_str()).collect::<Vec<_>>();
        // The preferred program first, then the others by name; nothing that
        // needs a terminal, nothing the user hid.
        assert_eq!(names("notes.txt"), ["Viewer", "Editor"]);
        // A Python file is text too, but the user took the editor off it.
        assert_eq!(names("script.py"), ["Viewer", "PyCharm"]);
        assert_eq!(names("photo.png"), ["Viewer"]);
        assert!(names("backup.tar.gz").is_empty());
        let folders: Vec<&str> = desktop.apps_for("inode/directory").into_iter().map(|i| desktop.apps[i].name.as_str()).collect();
        assert_eq!(folders, ["Files"]);

        let file = Path::new("/home/me/my notes.txt");
        let run = |name: &str| desktop.command(desktop.apps.iter().position(|app| app.name == name).unwrap(), file).unwrap();
        assert_eq!(run("Editor"), ["editor", "--new-window", "/home/me/my notes.txt"]);
        assert_eq!(run("PyCharm"), ["/opt/py charm/bin/charm", "/home/me/my notes.txt"]);
        assert_eq!(run("Viewer"), ["viewer", "/home/me/my notes.txt"]);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn command_lines() {
        let file = Path::new("/tmp/a b.txt");
        assert_eq!(command_line("app --name %c --file=%f %i", file), ["app", "--name", "--file=/tmp/a b.txt"]);
        assert_eq!(command_line(r#"sh -c "echo \"100%%\" \$HOME" %u"#, file), ["sh", "-c", "echo \"100%\" $HOME", "/tmp/a b.txt"]);
        assert_eq!(command_line(r"env\sVAR=1 app", file), ["env", "VAR=1", "app", "/tmp/a b.txt"]);
        assert!(command_line("", file).is_empty());
    }

    #[test]
    fn icons_from_the_theme() {
        let (root, desktop) = made_up("icons");
        let icon = |name: &str, px: u32| desktop.icon_file(name, px).map(|file| file.strip_prefix(root.join("usr/share/icons")).unwrap().to_string_lossy().replace('\\', "/"));
        // The theme named in the settings, at the size that fits best.
        assert_eq!(icon("script.py", 16).as_deref(), Some("Fancy/16x16/mimetypes/text-x-python.png"));
        assert_eq!(icon("script.py", 32).as_deref(), Some("Fancy/48x48/mimetypes/text-x-python.png"));
        assert_eq!(icon("script.py", 256).as_deref(), Some("Fancy/48x48/mimetypes/text-x-python.png"));
        // No icon of its own: the one for its kind, from the theme this one builds on.
        assert_eq!(icon("notes.txt", 32).as_deref(), Some("Plain/32x32/mimetypes/text-x-generic.png"));
        assert_eq!(icon("backup.tar.gz", 32).as_deref(), Some("Plain/32x32/mimetypes/package-x-generic.png"));
        // A drawing fits every size.
        assert_eq!(icon("photo.png", 256).as_deref(), Some("Fancy/scalable/mimetypes/image-x-generic.svg"));
        assert_eq!(icon("a.unknown", 32), None);
        fs::remove_dir_all(root).unwrap();
    }
}
