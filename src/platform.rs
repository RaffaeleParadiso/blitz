//! OS integration: sidebar places, drives, WSL bridges, opening files and
//! terminals, and path normalisation for whatever the user types.

use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;

#[cfg(windows)]
use crate::fsx::{Entry, F_DIR, F_DRIVE, NO_TIME};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[allow(dead_code)] // which variants are used depends on the OS
pub enum PlaceIcon {
    Home,
    Desktop,
    Documents,
    Downloads,
    Music,
    Pictures,
    Videos,
    Computer,
    Drive,
    Removable,
    Network,
    Linux,
    Folder,
    Cloud,
}

#[derive(Clone, Debug)]
pub struct Place {
    pub label: String,
    pub path: PathBuf,
    pub icon: PlaceIcon,
}

pub enum SidebarMsg {
    Places(Vec<Place>),
    Drives(Vec<Place>),
    Extra(&'static str, Vec<Place>),
    Cloud(Vec<Place>),
    Mounted(Vec<Place>),
}

/// Name of the virtual root that lists the drives (Windows only; its path is empty).
pub const ROOT_LABEL: &str = "This PC";

/// Gathers everything the sidebar shows on a worker thread. Results arrive
/// in pieces: known folders are instant, drives are fast, and the WSL distro
/// list (which has to ask `wsl.exe`) trails in a moment later.
pub fn scan_sidebar(tx: Sender<SidebarMsg>, ctx: eframe::egui::Context) {
    std::thread::Builder::new()
        .name("sidebar".into())
        .spawn(move || {
            let _ = tx.send(SidebarMsg::Places(quick_places()));
            ctx.request_repaint();
            let _ = tx.send(SidebarMsg::Drives(drives()));
            ctx.request_repaint();
            let _ = tx.send(SidebarMsg::Cloud(cloud_places()));
            let _ = tx.send(SidebarMsg::Mounted(mounted_shares()));
            ctx.request_repaint();
            let (title, extra) = extras();
            let _ = tx.send(SidebarMsg::Extra(title, extra));
            ctx.request_repaint();
        })
        .ok();
}

fn quick_places() -> Vec<Place> {
    let candidates = [
        ("Home", dirs::home_dir(), PlaceIcon::Home),
        ("Desktop", dirs::desktop_dir(), PlaceIcon::Desktop),
        ("Documents", dirs::document_dir(), PlaceIcon::Documents),
        ("Downloads", dirs::download_dir(), PlaceIcon::Downloads),
        ("Pictures", dirs::picture_dir(), PlaceIcon::Pictures),
        ("Music", dirs::audio_dir(), PlaceIcon::Music),
        ("Videos", dirs::video_dir(), PlaceIcon::Videos),
    ];
    let mut out: Vec<Place> = Vec::new();
    for (label, path, icon) in candidates {
        let Some(path) = path else { continue };
        if out.iter().any(|p| p.path == path) || !path.is_dir() {
            continue;
        }
        out.push(Place { label: label.to_string(), path, icon });
    }
    out
}

/// What a search of the whole computer covers: every fixed disk on Windows,
/// the whole tree on Linux (the index leaves out virtual and network mounts).
pub fn index_roots() -> Vec<PathBuf> {
    #[cfg(windows)]
    {
        const DRIVE_FIXED: u32 = 3;
        drive_letters().into_iter().filter(|(_, kind)| *kind == DRIVE_FIXED).map(|(root, _)| PathBuf::from(root)).collect()
    }
    #[cfg(unix)]
    {
        vec![PathBuf::from("/")]
    }
}

pub fn home_dir() -> PathBuf {
    dirs::home_dir().unwrap_or_else(|| PathBuf::from(if cfg!(windows) { "C:\\" } else { "/" }))
}

// ------------------------------- Windows ----------------------------------

#[cfg(windows)]
fn drive_letters() -> Vec<(String, u32)> {
    use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives};
    let mut out = Vec::new();
    // SAFETY: plain Win32 calls with a NUL-terminated root path.
    unsafe {
        let mask = GetLogicalDrives();
        for i in 0..26u32 {
            if mask & (1 << i) != 0 {
                let root = format!("{}:\\", (b'A' + i as u8) as char);
                let wide: Vec<u16> = root.encode_utf16().chain(std::iter::once(0)).collect();
                out.push((root, GetDriveTypeW(wide.as_ptr())));
            }
        }
    }
    out
}

#[cfg(windows)]
fn drives() -> Vec<Place> {
    let mut out = vec![Place { label: ROOT_LABEL.to_string(), path: PathBuf::new(), icon: PlaceIcon::Computer }];
    for (root, kind) in drive_letters() {
        let (what, icon) = match kind {
            2 => ("Removable", PlaceIcon::Removable),
            4 => ("Network", PlaceIcon::Network),
            5 => ("Optical", PlaceIcon::Removable),
            _ => ("Local disk", PlaceIcon::Drive),
        };
        out.push(Place { label: format!("{what} ({})", &root[..2]), path: PathBuf::from(root), icon });
    }
    out
}

/// Rows for the virtual "This PC" folder: one per drive, sized by capacity.
#[cfg(windows)]
pub fn drive_entries() -> Vec<Entry> {
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    drive_letters()
        .into_iter()
        .map(|(root, _)| {
            let wide: Vec<u16> = root.encode_utf16().chain(std::iter::once(0)).collect();
            let mut total = 0u64;
            // SAFETY: NUL-terminated path, valid out-pointer, the others may be null.
            unsafe {
                GetDiskFreeSpaceExW(wide.as_ptr(), std::ptr::null_mut(), &mut total, std::ptr::null_mut());
            }
            Entry::new(root, total, NO_TIME, F_DIR | F_DRIVE)
        })
        .collect()
}

/// WSL distros, reachable from Windows as `\\wsl.localhost\<name>`.
#[cfg(windows)]
fn extras() -> (&'static str, Vec<Place>) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut out = Vec::new();
    let result = std::process::Command::new("wsl.exe").args(["-l", "-q"]).creation_flags(CREATE_NO_WINDOW).output();
    if let Ok(o) = result {
        // wsl.exe prints UTF-16LE.
        let wide: Vec<u16> = o.stdout.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        for line in String::from_utf16_lossy(&wide).lines() {
            let name = line.trim().trim_matches('\0');
            if name.is_empty() || name.starts_with("docker-desktop") {
                continue;
            }
            out.push(Place {
                label: name.to_string(),
                path: PathBuf::from(format!(r"\\wsl.localhost\{name}\")),
                icon: PlaceIcon::Linux,
            });
        }
    }
    ("Linux (WSL)", out)
}

// -------------------------------- Unix ------------------------------------

#[cfg(unix)]
pub fn is_wsl() -> bool {
    std::env::var_os("WSL_DISTRO_NAME").is_some() || Path::new("/proc/sys/fs/binfmt_misc/WSLInterop").exists()
}

#[cfg(unix)]
fn mounts() -> Vec<PathBuf> {
    let Ok(text) = std::fs::read_to_string("/proc/mounts") else { return Vec::new() };
    let mut out: Vec<PathBuf> = Vec::new();
    for line in text.lines() {
        let Some(mp) = line.split_whitespace().nth(1) else { continue };
        // /proc/mounts escapes spaces as \040.
        let mp = mp.replace("\\040", " ");
        let wanted = ["/mnt/", "/media/", "/run/media/"].iter().any(|p| mp.starts_with(p));
        if !wanted || mp.starts_with("/mnt/wsl") {
            continue;
        }
        let p = PathBuf::from(mp);
        if !out.contains(&p) {
            out.push(p);
        }
    }
    out
}

#[cfg(unix)]
fn drives() -> Vec<Place> {
    let mut out = vec![Place { label: "File system".to_string(), path: PathBuf::from("/"), icon: PlaceIcon::Computer }];
    if !is_wsl() {
        for mp in mounts() {
            let label = mp.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            out.push(Place { label, path: mp, icon: PlaceIcon::Removable });
        }
    }
    out
}

/// Under WSL2 the Windows drives are mounted at `/mnt/<letter>`.
#[cfg(unix)]
fn extras() -> (&'static str, Vec<Place>) {
    let mut out = Vec::new();
    if is_wsl() {
        for mp in mounts() {
            let name = mp.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let label = if name.len() == 1 { format!("{}: drive", name.to_uppercase()) } else { name };
            out.push(Place { label, path: mp, icon: PlaceIcon::Drive });
        }
    }
    ("Windows", out)
}

// --------------------------- Paths and launching ---------------------------

/// The folder above `path`. On Windows the parent of a drive (or of a network
/// share) is the virtual "This PC" root, whose path is empty.
pub fn parent_of(path: &Path) -> Option<PathBuf> {
    if path.as_os_str().is_empty() {
        return None;
    }
    // The top folder of a server: above it is the list of drives, if any.
    if crate::remote::locate(path).is_some_and(|(_, folder)| folder == "/") || crate::onedrive::is_root(path) {
        return cfg!(windows).then(PathBuf::new);
    }
    match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => Some(p.to_path_buf()),
        _ if cfg!(windows) => Some(PathBuf::new()),
        _ => None,
    }
}

/// Short name for tabs and breadcrumbs.
pub fn display_name(path: &Path) -> String {
    if path.as_os_str().is_empty() {
        return ROOT_LABEL.to_string();
    }
    if crate::onedrive::is_root(path) {
        return "OneDrive".to_string();
    }
    match path.file_name() {
        Some(n) => n.to_string_lossy().into_owned(),
        None => {
            let s = path.to_string_lossy();
            let trimmed = s.trim_end_matches(['\\', '/']);
            if trimmed.is_empty() { s.into_owned() } else { trimmed.to_string() }
        }
    }
}

/// A path as it is shown and copied: a folder on a server as its address.
pub fn path_text(path: &Path) -> String {
    crate::remote::show(path).unwrap_or_else(|| path.to_string_lossy().into_owned())
}

/// The name a saved network place has in the sidebar.
pub fn place_label(path: &Path) -> String {
    if crate::onedrive::is(path) {
        return if crate::onedrive::is_root(path) { "OneDrive (online)".to_string() } else { format!("{} on OneDrive", display_name(path)) };
    }
    match crate::remote::locate(path) {
        Some((host, folder)) if folder == "/" => host.name,
        Some((host, _)) => format!("{} on {}", display_name(path), host.name),
        None => display_name(path),
    }
}

/// Turns address-bar input into a path: strips quotes, expands `~`, and
/// translates between Windows and WSL spellings so that either form can be
/// pasted on either side (`C:\Users` <-> `/mnt/c/Users`).
pub fn normalize_input(text: &str) -> PathBuf {
    let t = text.trim().trim_matches('"').trim();
    if t.is_empty() {
        return home_dir();
    }
    if t == "~" {
        return home_dir();
    }
    match crate::remote::typed(t) {
        Some(Ok(crate::remote::Typed::Folder(path))) => return path,
        Some(Ok(crate::remote::Typed::Home(host))) => return crate::remote::path_of(&host, "/"),
        _ => {}
    }
    if let Some(rest) = t.strip_prefix("~/").or_else(|| t.strip_prefix("~\\")) {
        return home_dir().join(rest);
    }
    let b = t.as_bytes();
    let drive_style = b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':';

    #[cfg(windows)]
    {
        if drive_style {
            let rest = t[2..].replace('/', "\\");
            let rest = rest.trim_start_matches('\\');
            return PathBuf::from(format!("{}:\\{}", (b[0] as char).to_ascii_uppercase(), rest));
        }
        // /mnt/c/Users -> C:\Users
        if let Some(rest) = t.strip_prefix("/mnt/") {
            let rb = rest.as_bytes();
            if !rb.is_empty() && rb[0].is_ascii_alphabetic() && (rb.len() == 1 || rb[1] == b'/') {
                let tail = rest[1..].trim_start_matches('/').replace('/', "\\");
                return PathBuf::from(format!("{}:\\{}", (rb[0] as char).to_ascii_uppercase(), tail));
            }
        }
        PathBuf::from(t.replace('/', "\\"))
    }
    #[cfg(unix)]
    {
        // C:\Users -> /mnt/c/Users (only meaningful under WSL, harmless elsewhere)
        if drive_style {
            let tail = t[2..].replace('\\', "/");
            let tail = tail.trim_start_matches('/');
            return PathBuf::from(format!("/mnt/{}/{}", (b[0] as char).to_ascii_lowercase(), tail));
        }
        PathBuf::from(t)
    }
}

/// Opens a web address in the user's browser.
pub fn open_link(url: &str) -> Result<(), String> {
    // Under WSL the browser is the one of Windows.
    #[cfg(unix)]
    if is_wsl() {
        use std::process::{Command, Stdio};
        if Command::new("rundll32.exe").args(["url.dll,FileProtocolHandler", url]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().is_ok() {
            return Ok(());
        }
    }
    open::that_detached(url).map_err(|e| e.to_string())
}

/// Opens a file with its default application.
pub fn open_path(path: &Path) -> Result<(), String> {
    match open::that_detached(path) {
        Ok(()) => Ok(()),
        Err(e) => {
            #[cfg(unix)]
            if is_wsl() && open_via_windows(path) {
                return Ok(());
            }
            Err(format!("Could not open {}: {e}", path.display()))
        }
    }
}

/// WSL fallback when no Linux opener is installed: hand the file to Windows.
#[cfg(unix)]
fn open_via_windows(path: &Path) -> bool {
    use std::process::{Command, Stdio};
    let Ok(out) = Command::new("wslpath").arg("-w").arg(path).output() else { return false };
    let win = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if win.is_empty() {
        return false;
    }
    Command::new("explorer.exe").arg(win).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().is_ok()
}

/// Shows the system's "Open with" chooser for a file.
pub fn open_with(path: &Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        std::process::Command::new("rundll32.exe")
            .arg("shell32.dll,OpenAs_RunDLL")
            .arg(path)
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("Could not show the Open with dialog: {e}"))
    }
    #[cfg(unix)]
    {
        // There is no chooser to show: the programs are listed in the menu (`file_openers`).
        let _ = path;
        Err("Pick a program from the Open with menu.".to_string())
    }
}

/// What this desktop knows about file types, icons and programs. Read once,
/// from a few dozen small files; `App::new` makes the first call on a
/// background thread.
#[cfg(unix)]
pub fn desktop() -> &'static crate::xdg::Desktop {
    static DESKTOP: std::sync::OnceLock<crate::xdg::Desktop> = std::sync::OnceLock::new();
    DESKTOP.get_or_init(crate::xdg::system)
}

/// Starts a program and lets it run on its own.
#[cfg(unix)]
fn launch(command: Option<Vec<String>>) -> Result<(), String> {
    use std::process::{Command, Stdio};
    let Some((program, arguments)) = command.as_deref().and_then(|c| c.split_first()) else {
        return Err("That program is not installed any more.".to_string());
    };
    let child = Command::new(program).args(arguments).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
    match child {
        Ok(mut child) => {
            // Someone has to take note when it ends, or the system keeps its remains around.
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            Ok(())
        }
        Err(e) => Err(format!("Could not start {program}: {e}")),
    }
}

/// The programs installed for opening a file with this name: a number to
/// give to [`open_file_with`], and the program's name. Windows shows its own
/// chooser instead ([`open_with`]), so the list is empty there.
pub fn file_openers(name: &str) -> Vec<(usize, &'static str)> {
    #[cfg(unix)]
    {
        let desktop = desktop();
        desktop.apps_for_file(name).into_iter().map(|index| (index, desktop.apps[index].name.as_str())).collect()
    }
    #[cfg(windows)]
    {
        let _ = name;
        Vec::new()
    }
}

/// Opens a file with a program from [`file_openers`].
pub fn open_file_with(path: &Path, opener: usize) -> Result<(), String> {
    #[cfg(unix)]
    {
        launch(desktop().command(opener, path))
    }
    #[cfg(windows)]
    {
        let _ = (path, opener);
        Err("Use Open with… to pick a program.".to_string())
    }
}

/// A program the system offers for opening a folder: its file manager, an
/// editor, a terminal ("Open Git Bash here") and so on.
pub struct FolderOpener {
    /// As the system words it in its own right-click menu.
    pub label: String,
    /// The system's name for the command; on Linux, the program's place in
    /// the desktop's list.
    verb: String,
}

/// The programs registered for folders, read once: a program installed
/// later shows up the next time Blitz starts. The first call reads the
/// registry, so `App::new` makes it on a background thread.
pub fn folder_openers() -> &'static [FolderOpener] {
    static LIST: std::sync::OnceLock<Vec<FolderOpener>> = std::sync::OnceLock::new();
    LIST.get_or_init(|| {
        #[cfg(windows)]
        {
            let mut list = registered_folder_verbs();
            list.sort_by_cached_key(|opener| opener.label.to_lowercase());
            // "explore" is Explorer's own command, whatever opens folders by default.
            list.insert(0, FolderOpener { label: "File Explorer".to_string(), verb: "explore".to_string() });
            list
        }
        #[cfg(unix)]
        {
            let desktop = desktop();
            desktop.apps_for("inode/directory").into_iter().map(|index| FolderOpener { label: desktop.apps[index].name.clone(), verb: index.to_string() }).collect()
        }
    })
}

/// Opens a folder with entry `opener` of [`folder_openers`].
pub fn open_folder_with(path: &Path, opener: usize) -> Result<(), String> {
    let Some(opener) = folder_openers().get(opener) else {
        return Err("That program is not offered for folders any more.".to_string());
    };
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::Shell::ShellExecuteW;
        use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        let verb = wide(&opener.verb);
        let folder = wide(&path.to_string_lossy());
        // SAFETY: every pointer is a NUL-terminated buffer that outlives the call.
        let result = unsafe { ShellExecuteW(std::ptr::null_mut(), verb.as_ptr(), folder.as_ptr(), std::ptr::null(), folder.as_ptr(), SW_SHOWNORMAL) };
        // By the system's convention anything above 32 means it started.
        if result as usize > 32 { Ok(()) } else { Err(format!("Could not open {} with {}", display_name(path), opener.label)) }
    }
    #[cfg(unix)]
    {
        launch(opener.verb.parse().ok().and_then(|index| desktop().command(index, path)))
    }
}

/// Menu text as programs register it ("Open Git Ba&sh here"), without the
/// mark in front of its keyboard letter.
#[cfg(any(windows, test))]
fn plain_label(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '&' {
            // "&&" stands for a real ampersand.
            if chars.peek() == Some(&'&') {
                chars.next();
                out.push('&');
            }
            continue;
        }
        out.push(c);
    }
    out.trim().to_string()
}

#[cfg(windows)]
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// The commands other programs added to the right-click menu of folders.
#[cfg(windows)]
fn registered_folder_verbs() -> Vec<FolderOpener> {
    let mut list: Vec<FolderOpener> = Vec::new();
    for class in ["Directory", "Folder"] {
        let shell = format!("{class}\\shell");
        for verb in registry::subkeys(&shell) {
            let key = format!("{shell}\\{verb}");
            let command = format!("{key}\\command");
            // Only entries that start a program: Explorer's own ones (new
            // window, pin to Quick access...) hand over to a system component.
            let starts_program = registry::text(&command, "").is_some_and(|line| !line.trim().is_empty()) && !registry::has(&command, "DelegateExecute");
            let hidden = ["ProgrammaticAccessOnly", "LegacyDisable", "HideBasedOnVelocityId"].iter().any(|flag| registry::has(&key, flag));
            let known = verb.eq_ignore_ascii_case("Blitz") || list.iter().any(|opener| opener.verb.eq_ignore_ascii_case(&verb));
            if !starts_program || hidden || known {
                continue;
            }
            let raw = registry::text(&key, "MUIVerb").or_else(|| registry::text(&key, "")).unwrap_or_default();
            // "@some.dll,-123" points at a text inside a program file.
            let raw = if raw.starts_with('@') { registry::indirect(&raw).unwrap_or_default() } else { raw };
            let label = plain_label(&raw);
            list.push(FolderOpener { label: if label.is_empty() { verb.clone() } else { label }, verb });
        }
    }
    list
}

/// Reading the part of the registry that describes file types.
#[cfg(windows)]
mod registry {
    use super::wide;
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CLASSES_ROOT, KEY_READ, RRF_NOEXPAND, RRF_RT_ANY, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ, RegCloseKey, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW,
    };
    use windows_sys::Win32::UI::Shell::SHLoadIndirectString;

    fn until_nul(buffer: &[u16]) -> String {
        let end = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
        String::from_utf16_lossy(&buffer[..end])
    }

    /// The text value `name` of `key` ("" is the key's default value).
    pub fn text(key: &str, name: &str) -> Option<String> {
        let (key, name) = (wide(key), wide(name));
        let mut buffer = [0u16; 2048];
        let mut bytes = (buffer.len() * 2) as u32;
        // SAFETY: the strings are NUL-terminated and `bytes` is the size of `buffer`.
        let status = unsafe {
            RegGetValueW(
                HKEY_CLASSES_ROOT,
                key.as_ptr(),
                name.as_ptr(),
                RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | RRF_NOEXPAND,
                std::ptr::null_mut(),
                buffer.as_mut_ptr().cast(),
                &mut bytes,
            )
        };
        (status == ERROR_SUCCESS).then(|| until_nul(&buffer))
    }

    /// Whether `key` has a value called `name`, of any kind.
    pub fn has(key: &str, name: &str) -> bool {
        let (key, name) = (wide(key), wide(name));
        // SAFETY: the strings are NUL-terminated; nothing is written back.
        let status = unsafe { RegGetValueW(HKEY_CLASSES_ROOT, key.as_ptr(), name.as_ptr(), RRF_RT_ANY, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()) };
        status == ERROR_SUCCESS
    }

    /// The names of the keys directly under `key`.
    pub fn subkeys(key: &str) -> Vec<String> {
        let key = wide(key);
        let mut handle: HKEY = std::ptr::null_mut();
        // SAFETY: `key` is NUL-terminated and `handle` receives the opened key.
        if unsafe { RegOpenKeyExW(HKEY_CLASSES_ROOT, key.as_ptr(), 0, KEY_READ, &mut handle) } != ERROR_SUCCESS {
            return Vec::new();
        }
        let mut names = Vec::new();
        for index in 0.. {
            let mut buffer = [0u16; 256];
            let mut len = buffer.len() as u32;
            // SAFETY: `len` is the size of `buffer`; the optional outputs are not asked for.
            let status = unsafe {
                RegEnumKeyExW(handle, index, buffer.as_mut_ptr(), &mut len, std::ptr::null(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut())
            };
            if status != ERROR_SUCCESS {
                break;
            }
            names.push(until_nul(&buffer));
        }
        // SAFETY: `handle` was opened above and is not used afterwards.
        unsafe { RegCloseKey(handle) };
        names
    }

    /// Resolves "@some.dll,-123" to the text it points at.
    pub fn indirect(source: &str) -> Option<String> {
        let source = wide(source);
        let mut buffer = [0u16; 512];
        // SAFETY: `source` is NUL-terminated and the size given is that of `buffer`.
        let result = unsafe { SHLoadIndirectString(source.as_ptr(), buffer.as_mut_ptr(), buffer.len() as u32, std::ptr::null()) };
        (result == 0).then(|| until_nul(&buffer)).filter(|text| !text.is_empty())
    }
}

/// Opens a terminal in `dir`.
pub fn open_terminal(dir: &Path) -> Result<(), String> {
    use std::process::Command;
    #[cfg(windows)]
    {
        if Command::new("wt.exe").arg("-d").arg(dir).spawn().is_ok() {
            return Ok(());
        }
        Command::new("cmd.exe")
            .args(["/C", "start", "", "powershell.exe", "-NoExit"])
            .current_dir(dir)
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("Could not start a terminal: {e}"))
    }
    #[cfg(unix)]
    {
        use std::process::Stdio;
        if is_wsl() && Command::new("wt.exe").arg("-d").arg(dir).stderr(Stdio::null()).spawn().is_ok() {
            return Ok(());
        }
        let candidates: [(&str, &[&str]); 6] = [
            ("x-terminal-emulator", &[]),
            ("gnome-terminal", &[]),
            ("konsole", &[]),
            ("xfce4-terminal", &[]),
            ("alacritty", &[]),
            ("xterm", &[]),
        ];
        for (bin, args) in candidates {
            if Command::new(bin).args(args).current_dir(dir).stderr(Stdio::null()).spawn().is_ok() {
                return Ok(());
            }
        }
        Err("No terminal emulator found".to_string())
    }
}

// ------------------------- Network and cloud places -------------------------

/// Turns what the user typed into a folder path for a network place.
///
/// Windows shares are ordinary paths (`\\server\share`), so `smb://` addresses
/// are simply rewritten. On Linux, `smb://` addresses are handed to the
/// desktop's own mounting service (`gio mount`), which exposes them as
/// folders. `sftp://` addresses never get here: those are opened by the
/// built-in client (see `remote`).
pub fn network_place(typed: &str) -> Result<PathBuf, String> {
    let text = typed.trim().trim_matches('"').trim();
    if text.is_empty() {
        return Err("Type the address of a shared folder first.".to_string());
    }
    let scheme = text.split_once("://").map(|(s, rest)| (s.to_ascii_lowercase(), rest));
    #[cfg(windows)]
    {
        match scheme {
            Some((s, rest)) if s == "smb" || s == "file" => {
                let rest = rest.trim_matches('/').replace('/', "\\");
                if rest.is_empty() { Err("That address has no server name.".to_string()) } else { Ok(PathBuf::from(format!(r"\\{rest}"))) }
            }
            Some((s, _)) => Err(format!(
                "{}:// places cannot be opened directly on Windows. Mount it as a drive with another tool (or inside WSL) and add that folder instead.",
                s
            )),
            None if text.starts_with("//") || text.starts_with(r"\\") => Ok(PathBuf::from(text.replace('/', "\\"))),
            None => Ok(normalize_input(text)),
        }
    }
    #[cfg(unix)]
    {
        use std::process::{Command, Stdio};
        let Some((_, rest)) = scheme else { return Ok(normalize_input(text)) };
        // "user@server/share" -> "server"
        let host = rest.split('/').next().unwrap_or("").rsplit('@').next().unwrap_or("").to_string();
        if host.is_empty() {
            return Err("That address has no server name.".to_string());
        }
        let mounts = || -> Vec<PathBuf> {
            let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR") else { return Vec::new() };
            std::fs::read_dir(Path::new(&runtime).join("gvfs")).map(|rd| rd.flatten().map(|e| e.path()).collect()).unwrap_or_default()
        };
        let find = |list: &[PathBuf]| list.iter().find(|p| p.to_string_lossy().contains(&host)).cloned();
        if let Some(found) = find(&mounts()) {
            return Ok(found);
        }
        // Ask the desktop to mount it; this only works without a password prompt.
        let mounted = Command::new("gio").args(["mount", text]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
        match (mounted, find(&mounts())) {
            (_, Some(found)) => Ok(found),
            (Err(_), None) => Err("Network addresses need the desktop's mounting service (gio), which was not found. Mount the share and add its folder instead.".to_string()),
            (Ok(_), None) => Err("Could not mount that address. If it needs a password, connect to it once in your desktop's file manager, then add it here again.".to_string()),
        }
    }
}

/// Folders kept in sync by cloud storage apps, where they are installed.
fn cloud_places() -> Vec<Place> {
    let mut out: Vec<Place> = Vec::new();
    let mut add = |label: &str, path: PathBuf| {
        // The same folder can be spelled differently (case, trailing slash) by different sources.
        let key = |p: &Path| p.to_string_lossy().trim_end_matches(['\\', '/']).to_lowercase();
        if path.is_dir() && !out.iter().any(|p| key(&p.path) == key(&path)) {
            // Two different folders with one name (say, an old OneDrive folder
            // next to the current one) are told apart by where they are.
            let label = if out.iter().any(|p| p.label == label) {
                let parent = path.parent().map(display_name).unwrap_or_default();
                format!("{label} ({parent})")
            } else {
                label.to_string()
            };
            out.push(Place { label, path, icon: PlaceIcon::Cloud });
        }
    };
    for (label, var) in [("OneDrive", "OneDrive"), ("OneDrive", "OneDriveConsumer"), ("OneDrive (work)", "OneDriveCommercial")] {
        if let Some(path) = std::env::var_os(var) {
            add(label, PathBuf::from(path));
        }
    }
    let home = home_dir();
    for (label, folder) in [
        ("OneDrive", "OneDrive"),
        ("Dropbox", "Dropbox"),
        ("Google Drive", "Google Drive"),
        ("Google Drive", "GoogleDrive"),
        ("iCloud Drive", "iCloudDrive"),
        ("Nextcloud", "Nextcloud"),
        ("pCloud", "pCloudDrive"),
        ("MEGA", "MEGA"),
    ] {
        add(label, home.join(folder));
    }
    // Google Drive for desktop mounts itself as a drive on Windows.
    #[cfg(windows)]
    for (root, _) in drive_letters() {
        add("Google Drive", PathBuf::from(format!("{root}My Drive")));
    }
    out
}

/// Network shares that are currently mounted (Linux: through the desktop).
fn mounted_shares() -> Vec<Place> {
    #[cfg(unix)]
    {
        let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR") else { return Vec::new() };
        let Ok(entries) = std::fs::read_dir(Path::new(&runtime).join("gvfs")) else { return Vec::new() };
        entries
            .flatten()
            .map(|e| Place { label: e.file_name().to_string_lossy().into_owned(), path: e.path(), icon: PlaceIcon::Network })
            .collect()
    }
    #[cfg(windows)]
    {
        Vec::new() // mapped network drives already appear under Drives
    }
}

// ------------------------- Dragging files out ------------------------------

/// Runs an operating-system drag-and-drop with `paths` as the payload, so
/// they can be dropped on any other application. Blocks until the drop (or
/// cancel). Returns false if no OS drag could be started.
///
/// Windows: the shell builds the data object for us (every format other
/// programs expect, not just a file list) and supplies the default drop
/// source, so there is no hand-written COM object here.
#[cfg(windows)]
pub fn start_os_drag(paths: &[PathBuf]) -> bool {
    use windows::Win32::System::Ole::{DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE, IDropSource};
    use windows::Win32::UI::Shell::SHDoDragDrop;
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

    let Some(data) = file_data_object(paths) else { return false };
    // SAFETY: called on the UI thread, where the windowing layer has already
    // initialised OLE; `data` stays alive for the whole (modal) call.
    unsafe {
        let window = GetForegroundWindow();
        let effects = DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK;
        let _ = SHDoDragDrop(Some(window), &data, None::<&IDropSource>, effects);
    }
    true
}

/// A shell data object describing `paths`, as Explorer itself would offer them.
#[cfg(windows)]
fn file_data_object(paths: &[PathBuf]) -> Option<windows::Win32::System::Com::IDataObject> {
    use windows::Win32::System::Com::{IBindCtx, IDataObject};
    use windows::Win32::UI::Shell::Common::ITEMIDLIST;
    use windows::Win32::UI::Shell::{BHID_DataObject, ILCreateFromPathW, ILFree, SHCreateShellItemArrayFromIDLists};
    use windows::core::HSTRING;

    // SAFETY: every ID list created here is freed below, after the item
    // array (which copies them) has been built.
    unsafe {
        let owned: Vec<*mut ITEMIDLIST> = paths
            .iter()
            .map(|p| ILCreateFromPathW(&HSTRING::from(p.as_os_str())))
            .filter(|pidl| !pidl.is_null())
            .collect();
        if owned.is_empty() {
            return None;
        }
        let borrowed: Vec<*const ITEMIDLIST> = owned.iter().map(|p| *p as *const ITEMIDLIST).collect();
        let array = SHCreateShellItemArrayFromIDLists(&borrowed);
        for pidl in owned {
            ILFree(Some(pidl as *const ITEMIDLIST));
        }
        array.ok()?.BindToHandler::<_, IDataObject>(None::<&IBindCtx>, &BHID_DataObject).ok()
    }
}

/// Linux: speak the X11 drag-and-drop protocol ourselves (see `xdnd.rs`).
/// The drag then runs on its own thread until the button is released.
#[cfg(unix)]
pub fn start_os_drag(paths: &[PathBuf]) -> bool {
    crate::xdnd::start(paths.to_vec())
}

/// Whether a drag can continue outside the window on this system. On Linux
/// that takes an X server and the window itself running on X11 (the default
/// here whenever one is available; see `main.rs`).
pub fn can_drag_out() -> bool {
    #[cfg(windows)]
    {
        true
    }
    #[cfg(unix)]
    {
        let set = |name: &str| std::env::var_os(name).is_some_and(|v| !v.is_empty());
        set("DISPLAY") && !set("WAYLAND_DISPLAY")
    }
}

/// True while a drag handed to the system is still in flight.
pub fn os_drag_running() -> bool {
    #[cfg(unix)]
    {
        crate::xdnd::running()
    }
    #[cfg(windows)]
    {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_labels() {
        assert_eq!(plain_label("Open Git Ba&sh here"), "Open Git Bash here");
        assert_eq!(plain_label("Apri con C&ursor"), "Apri con Cursor");
        assert_eq!(plain_label("Save && close "), "Save & close");
        assert_eq!(plain_label(""), "");
    }

    /// File Explorer is always offered first; Blitz never offers itself.
    #[cfg(windows)]
    #[test]
    fn folder_programs() {
        let openers = folder_openers();
        assert_eq!(openers[0].label, "File Explorer");
        assert!(openers.iter().all(|opener| !opener.label.is_empty() && !opener.verb.eq_ignore_ascii_case("Blitz")));
        assert!(open_folder_with(Path::new(r"C:\"), openers.len()).is_err());
    }

    #[test]
    fn parents() {
        #[cfg(windows)]
        {
            assert_eq!(parent_of(Path::new(r"C:\Users\x")), Some(PathBuf::from(r"C:\Users")));
            assert_eq!(parent_of(Path::new(r"C:\")), Some(PathBuf::new()));
            assert_eq!(parent_of(Path::new(r"\\wsl.localhost\Ubuntu\")), Some(PathBuf::new()));
            assert_eq!(parent_of(Path::new(r"\\wsl.localhost\Ubuntu\home")), Some(PathBuf::from(r"\\wsl.localhost\Ubuntu\")));
            assert_eq!(parent_of(Path::new("")), None);
        }
        #[cfg(unix)]
        {
            assert_eq!(parent_of(Path::new("/home/x")), Some(PathBuf::from("/home")));
            assert_eq!(parent_of(Path::new("/")), None);
        }
    }

    #[test]
    fn input_paths() {
        #[cfg(windows)]
        {
            assert_eq!(normalize_input(r#""C:\Users""#), PathBuf::from(r"C:\Users"));
            assert_eq!(normalize_input("c:"), PathBuf::from(r"C:\"));
            assert_eq!(normalize_input("C:/Users/x"), PathBuf::from(r"C:\Users\x"));
            assert_eq!(normalize_input("/mnt/d/work/a"), PathBuf::from(r"D:\work\a"));
            assert_eq!(normalize_input("/mnt/c"), PathBuf::from(r"C:\"));
        }
        #[cfg(unix)]
        {
            assert_eq!(normalize_input(r"C:\Users\x"), PathBuf::from("/mnt/c/Users/x"));
            assert_eq!(normalize_input(" /etc "), PathBuf::from("/etc"));
        }
    }

    #[test]
    fn names() {
        #[cfg(windows)]
        {
            assert_eq!(display_name(Path::new(r"C:\")), "C:");
            assert_eq!(display_name(Path::new(r"C:\Users")), "Users");
            assert_eq!(display_name(Path::new("")), ROOT_LABEL);
        }
        #[cfg(unix)]
        {
            assert_eq!(display_name(Path::new("/")), "/");
            assert_eq!(display_name(Path::new("/etc")), "etc");
        }
    }

    /// The object handed to other applications during a drag must carry the
    /// dragged files in the standard file-list format.
    #[cfg(windows)]
    #[test]
    fn drag_payload_lists_the_files() {
        use windows::Win32::System::Com::{DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL};
        use windows::Win32::System::Ole::{CF_HDROP, OleInitialize, ReleaseStgMedium};
        use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};

        let dir = std::env::temp_dir().join(format!("blitz-drag-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let files = [dir.join("one.txt"), dir.join("two words.txt")];
        for f in &files {
            std::fs::write(f, b"x").unwrap();
        }
        let mut seen = Vec::new();
        // SAFETY: plain COM calls on this thread; the medium is released after use.
        unsafe {
            let _ = OleInitialize(None);
            let data = file_data_object(&files).expect("shell data object");
            let format = FORMATETC {
                cfFormat: CF_HDROP.0,
                ptd: std::ptr::null_mut(),
                dwAspect: DVASPECT_CONTENT.0,
                lindex: -1,
                tymed: TYMED_HGLOBAL.0 as u32,
            };
            let mut medium = data.GetData(&format).expect("file list format");
            let drop = HDROP(medium.u.hGlobal.0);
            let count = DragQueryFileW(drop, u32::MAX, None);
            for i in 0..count {
                let mut buf = [0u16; 1024];
                let len = DragQueryFileW(drop, i, Some(&mut buf)) as usize;
                seen.push(PathBuf::from(String::from_utf16_lossy(&buf[..len])));
            }
            ReleaseStgMedium(&mut medium);
        }
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(seen, files);
    }
}
