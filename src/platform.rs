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
    match path.file_name() {
        Some(n) => n.to_string_lossy().into_owned(),
        None => {
            let s = path.to_string_lossy();
            let trimmed = s.trim_end_matches(['\\', '/']);
            if trimmed.is_empty() { s.into_owned() } else { trimmed.to_string() }
        }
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
        let _ = path;
        Err("Open with is not available on this system yet.".to_string())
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
/// are simply rewritten. On Linux, `smb://` and `sftp://` addresses are handed
/// to the desktop's own mounting service (`gio mount`), which exposes them as
/// folders. There is no built-in SFTP client: on Windows those need to be
/// mounted as a drive by another tool first.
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
