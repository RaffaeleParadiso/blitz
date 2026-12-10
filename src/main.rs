//! Blitz: a very fast file explorer for Windows and Linux / WSL2.
//!
//! Usage: `blitz [FOLDER]`
//!   --bench FOLDER        time the directory lister and exit
//!   --dark | --light      force a theme (default: follow the system)
//!   --fresh               ignore and do not save remembered settings (and always a new window)
//!   --at X,Y  --size W,H  window position and size, in points
//!   --wayland             (Linux) native Wayland window; files cannot be dragged out
//!   --software            draw on the processor and leave the graphics card alone
//!   --screenshot FILE     self-test: run the scripted steps, save a PNG, exit
//!     steps: --click X,Y  --dclick X,Y  --rclick X,Y  --ctrlclick X,Y  --shiftclick X,Y
//!            --drag X,Y X,Y  --press X,Y  --move X,Y  --release X,Y  --scroll X,Y LINES
//!            --key ctrl+shift+n  --type TEXT  --wait FRAMES  --shot FILE
//!            --select N  --filter TEXT  --deep  --props  --rename  --hidden  --resize W,H
//!            --do compress|extract|pin|preview|settings|search-inside|pause|resume|network|everywhere
//!                 |onedrive|onedrive-sign-in
//!     (--persist makes a scripted run load and save its own settings file)
//!     (the environment variable BLITZ_BREAK_OPENGL makes OpenGL fail to start,
//!      to try the other ways of drawing on a computer whose OpenGL is fine)
//!     (the environment variable BLITZ_ONEDRIVE_STAND_IN names a stand-in for
//!      Microsoft's service on this computer, http://127.0.0.1:PORT, which signs
//!      anyone in; nothing is then read from or written to the saved sign-in)

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod archive;
mod arcview;
mod cloud;
mod dirsize;
mod draw;
mod fonts;
mod fsx;
mod history;
mod icons;
mod index;
mod instance;
mod keys;
mod loader;
mod onedrive;
mod ops;
mod platform;
mod preview;
mod remote;
mod rename;
mod settings;
mod tab;
mod thumbs;
mod view;
#[cfg(unix)]
mod xdnd;
#[cfg(any(unix, test))]
mod xdg;
mod zipedit;

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use eframe::egui;

use app::{Hook, Options};

/// Linux: run on X11 whenever an X server is there (which includes XWayland
/// on Wayland desktops and WSLg), because that is the only route by which
/// this kind of window can drag files out to other applications. `--wayland`
/// opts back into a native Wayland window, without drag-out.
#[cfg(unix)]
fn choose_display_backend() {
    let set = |name: &str| std::env::var_os(name).is_some_and(|v| !v.is_empty());
    if set("DISPLAY") && !std::env::args().any(|a| a == "--wayland") {
        // SAFETY: the very first thing main does, before any thread exists.
        unsafe {
            std::env::remove_var("WAYLAND_DISPLAY");
            std::env::remove_var("WAYLAND_SOCKET");
        }
    }
}

fn main() {
    // Started by ssh to put a question to the window that is already open.
    if let Some(code) = remote::askpass_main() {
        std::process::exit(code);
    }
    let software = draw::software_asked();
    draw::prepare(software);
    #[cfg(unix)]
    choose_display_backend();

    let mut opts = Options::default();
    let mut bench: Option<PathBuf> = None;
    let (mut place, mut size) = (None, None);
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--wayland" | "--software" => {}
            "--bench" => bench = args.next().map(PathBuf::from),
            "--dark" => opts.dark = Some(true),
            "--light" => opts.dark = Some(false),
            "--screenshot" => opts.screenshot = args.next().map(PathBuf::from),
            "--select" => opts.hooks.push(Hook::Select(args.next().and_then(|n| n.parse().ok()).unwrap_or(1))),
            "--filter" => opts.hooks.push(Hook::Filter(args.next().unwrap_or_default())),
            "--deep" => opts.hooks.push(Hook::Deep),
            "--props" => opts.hooks.push(Hook::Props),
            "--rename" => opts.hooks.push(Hook::Rename),
            "--hidden" => opts.hooks.push(Hook::Hidden),
            "--do" => opts.hooks.push(Hook::Do(args.next().unwrap_or_default())),
            "--persist" => opts.persist = true,
            "--fresh" => opts.fresh = true,
            "--at" => place = args.next().and_then(|s| parse_pos(&s)),
            "--size" => size = args.next().and_then(|s| parse_pos(&s)),
            "--resize" => {
                if let Some(size) = args.next().and_then(|s| parse_pos(&s)) {
                    opts.hooks.push(Hook::Resize(size.x, size.y));
                }
            }
            "--click" | "--dclick" | "--rclick" | "--ctrlclick" | "--shiftclick" => {
                let Some(pos) = args.next().and_then(|s| parse_pos(&s)) else { continue };
                let (button, count) = match arg.as_str() {
                    "--rclick" => (egui::PointerButton::Secondary, 1),
                    "--dclick" => (egui::PointerButton::Primary, 2),
                    _ => (egui::PointerButton::Primary, 1),
                };
                let modifiers = match arg.as_str() {
                    "--ctrlclick" => egui::Modifiers::COMMAND | egui::Modifiers::CTRL,
                    "--shiftclick" => egui::Modifiers::SHIFT,
                    _ => egui::Modifiers::NONE,
                };
                opts.hooks.push(Hook::Click { pos, button, modifiers, count });
            }
            "--press" | "--move" | "--release" => {
                let Some(pos) = args.next().and_then(|s| parse_pos(&s)) else { continue };
                let pressed = match arg.as_str() {
                    "--press" => Some(true),
                    "--release" => Some(false),
                    _ => None,
                };
                opts.hooks.push(Hook::Pointer { pos, pressed });
            }
            "--drag" => {
                let (from, to) = (args.next().and_then(|s| parse_pos(&s)), args.next().and_then(|s| parse_pos(&s)));
                if let (Some(from), Some(to)) = (from, to) {
                    opts.hooks.push(Hook::Drag(from, to));
                }
            }
            "--scroll" => {
                let (pos, lines) = (args.next().and_then(|s| parse_pos(&s)), args.next().and_then(|n| n.parse().ok()));
                if let (Some(pos), Some(lines)) = (pos, lines) {
                    opts.hooks.push(Hook::Scroll(pos, lines));
                }
            }
            "--key" => {
                if let Some((modifiers, key)) = args.next().and_then(|s| parse_key(&s)) {
                    opts.hooks.push(Hook::Key(modifiers, key));
                }
            }
            "--type" => opts.hooks.push(Hook::Type(args.next().unwrap_or_default())),
            "--wait" => opts.hooks.push(Hook::Wait(args.next().and_then(|n| n.parse().ok()).unwrap_or(10))),
            "--shot" => {
                opts.hooks.push(Hook::Wait(8));
                opts.hooks.push(Hook::Shot(args.next().map(PathBuf::from).unwrap_or_default()));
            }
            other if !other.starts_with("--") => opts.start = Some(platform::normalize_input(other)),
            other => eprintln!("ignoring unknown option {other}"),
        }
    }

    if let Some(dir) = bench {
        run_bench(&dir);
        return;
    }

    // One window: if Blitz is already running, give it the folder and leave.
    if !opts.selftest() && !opts.fresh {
        let one_window = settings::Settings::file_path(opts.profile())
            .and_then(|p| settings::Settings::load(&p))
            .is_none_or(|s| s.single_instance);
        if one_window {
            if instance::hand_over(opts.start.as_deref()) {
                return;
            }
            opts.incoming = instance::listen();
        }
    }

    // Window size and position, panel widths and our own settings are kept
    // in one file under the user's data folder. Scripted runs use a separate
    // file (and only touch it with --persist) so they never disturb real use.
    let selftest = opts.selftest();
    let remember = opts.persist || !(selftest || opts.fresh);
    let app_id = opts.profile();
    let size = size.unwrap_or(egui::pos2(1120.0, 720.0));
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("Blitz")
        .with_app_id(app_id)
        .with_inner_size([size.x, size.y])
        .with_min_inner_size([560.0, 340.0])
        .with_icon(app_icon())
        .with_drag_and_drop(true);
    if let Some(place) = place {
        viewport = viewport.with_position(place);
    }
    // In a self-contained folder that file lies in `data` beside the program.
    let persistence_path = settings::portable_home(app_id).map(|home| home.join("data")).and_then(|data| {
        std::fs::create_dir_all(&data).ok()?;
        Some(data.join("app.ron"))
    });
    let options = || eframe::NativeOptions { viewport: viewport.clone(), vsync: true, persist_window: remember, persistence_path: persistence_path.clone(), ..Default::default() };
    // OpenGL, and if this computer has none that starts, the next way of drawing.
    if let Err(failures) = draw::open(app_id, &options, opts, software) {
        draw::tell(&failures, selftest);
        std::process::exit(1);
    }
}

/// "X,Y" in points.
fn parse_pos(s: &str) -> Option<egui::Pos2> {
    let (x, y) = s.split_once(',')?;
    Some(egui::pos2(x.trim().parse().ok()?, y.trim().parse().ok()?))
}

/// "ctrl+shift+n", "F2", "alt+ArrowLeft", ...
fn parse_key(s: &str) -> Option<(egui::Modifiers, egui::Key)> {
    let mut modifiers = egui::Modifiers::NONE;
    let mut key = None;
    for part in s.split('+') {
        match part.to_ascii_lowercase().as_str() {
            "ctrl" => modifiers = modifiers | egui::Modifiers::COMMAND | egui::Modifiers::CTRL,
            "shift" => modifiers = modifiers | egui::Modifiers::SHIFT,
            "alt" => modifiers = modifiers | egui::Modifiers::ALT,
            // Key names are case sensitive ("Enter", "F2"); accept "enter" and "f2" too.
            _ => {
                let mut capital = part.to_string();
                if let Some(first) = capital.get_mut(0..1) {
                    first.make_ascii_uppercase();
                }
                key = egui::Key::from_name(part).or_else(|| egui::Key::from_name(&capital));
            }
        }
    }
    Some((modifiers, key?))
}

/// Times the lister on its own (no window): `blitz --bench C:\Windows\System32`.
fn run_bench(dir: &std::path::Path) {
    attach_console();
    let cancel = AtomicBool::new(false);
    let mut best = f64::MAX;
    let mut count = 0;
    let mut sort_ms = 0.0;
    for _ in 0..7 {
        let mut all = Vec::new();
        let t = Instant::now();
        if let Err(e) = fsx::list_dir(dir, &cancel, &mut |batch| all.extend(batch)) {
            println!("cannot list {}: {e}", dir.display());
            return;
        }
        best = best.min(t.elapsed().as_secs_f64() * 1e3);
        let t = Instant::now();
        fsx::sort_entries(&mut all, fsx::SortKey::Name, true);
        sort_ms = t.elapsed().as_secs_f64() * 1e3;
        count = all.len();
    }
    println!("{}: {count} entries, list {best:.2} ms (best of 7), sort {sort_ms:.2} ms", dir.display());

    // The same folder through the standard library, building the same rows.
    let mut std_best = f64::MAX;
    for _ in 0..7 {
        let t = Instant::now();
        let mut all = Vec::new();
        if let Ok(rd) = std::fs::read_dir(dir) {
            for e in rd.flatten() {
                let Ok(md) = e.metadata() else { continue };
                let name = e.file_name().to_string_lossy().into_owned();
                let flags = if md.is_dir() { fsx::F_DIR } else { 0 };
                all.push(fsx::Entry::new(name, md.len(), loader::unix_mtime(&md), flags));
            }
        }
        std::hint::black_box(&all);
        std_best = std_best.min(t.elapsed().as_secs_f64() * 1e3);
    }
    println!("  via std::fs::read_dir + metadata: {std_best:.2} ms");
}

/// Release builds are GUI-subsystem programs on Windows, so `--bench` has to
/// attach to the console it was started from to be able to print.
fn attach_console() {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
        // SAFETY: no pointers involved; failure just means there is no parent console.
        unsafe {
            AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}

/// The icon of the window and the taskbar: the same picture that is built
/// into blitz.exe (packaging/windows/blitz.ico, its largest size).
fn app_icon() -> egui::IconData {
    let ico = include_bytes!("../packaging/windows/blitz.ico");
    match image::load_from_memory_with_format(ico, image::ImageFormat::Ico) {
        Ok(picture) => {
            let picture = picture.into_rgba8();
            egui::IconData { width: picture.width(), height: picture.height(), rgba: picture.into_raw() }
        }
        Err(_) => egui::IconData::default(),
    }
}
