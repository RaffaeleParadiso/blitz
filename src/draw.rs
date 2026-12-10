//! Getting the window onto the screen, on any computer.
//!
//! The interface is drawn as triangles by the graphics card, through OpenGL:
//! that is what keeps a folder of a hundred thousand files scrolling smoothly,
//! and every graphics chip of the last fifteen years can do it. But some
//! computers offer no usable OpenGL at all: a Windows PC without a graphics
//! driver (a fresh installation, many virtual machines, a remote desktop
//! session) only has the version of 1997, and on Linux a driver that broke
//! with an update takes OpenGL down with it.
//!
//! So the window is opened by trying, in this order:
//!
//! 1. **OpenGL**, as always.
//! 2. **The system's other interface**: Direct3D 12 on Windows, Vulkan (or
//!    OpenGL ES) on Linux. With a graphics card it uses the card; without one
//!    it ends on the renderer that works on the processor alone, which Windows
//!    10 and 11 always have (WARP) and Linux has where Mesa's is installed
//!    (lavapipe).
//! 3. On Linux, once more from the start **with the graphics card left out**:
//!    Mesa's OpenGL on the processor (llvmpipe), chosen by name so that a
//!    broken driver of another maker is not asked again.
//!
//! `--software` goes straight to drawing on the processor, for a computer
//! whose graphics driver starts but misbehaves.
//!
//! A way that fails before the window exists costs a fraction of a second and
//! leaves nothing behind; only when none works is there a message instead of
//! a window.

use std::cell::RefCell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;
use std::sync::Arc;

use eframe::{egui_wgpu, wgpu};

use crate::app::{App, Options};

/// Whether the command line asks for drawing on the processor.
pub fn software_asked() -> bool {
    std::env::args().any(|a| a == "--software")
}

/// What has to be settled before anything of the graphics system is loaded.
/// Call it first thing, while the program still has a single thread.
pub fn prepare(software: bool) {
    #[cfg(unix)]
    if software {
        // SAFETY: the very first thing main does, before any thread exists.
        unsafe {
            // Mesa: draw on the processor.
            std::env::set_var("LIBGL_ALWAYS_SOFTWARE", "1");
            // Where several makers' OpenGL is installed side by side, take Mesa's.
            std::env::set_var("__GLX_VENDOR_LIBRARY_NAME", "mesa");
        }
    }
    #[cfg(not(unix))]
    let _ = software;
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Way {
    OpenGl,
    /// Direct3D 12 on Windows; Vulkan or OpenGL ES on Linux. `processor`
    /// takes only a renderer that does not need a graphics card.
    Other { processor: bool },
}

impl Way {
    fn name(self) -> &'static str {
        match self {
            Way::OpenGl => "OpenGL",
            Way::Other { .. } if cfg!(windows) => "Direct3D 12",
            Way::Other { .. } => "Vulkan",
        }
    }

    fn set(self, native: &mut eframe::NativeOptions) {
        match self {
            Way::OpenGl => {
                native.renderer = eframe::Renderer::Glow;
                // For trying the other ways on a computer whose OpenGL is fine:
                // ask it for something no driver has.
                if std::env::var_os("BLITZ_BREAK_OPENGL").is_some() {
                    native.multisampling = 200;
                }
            }
            Way::Other { processor } => {
                native.renderer = eframe::Renderer::Wgpu;
                if let egui_wgpu::WgpuSetup::CreateNew(new) = &mut native.wgpu_options.wgpu_setup {
                    // A file list does not need the strong card of a laptop that has two.
                    new.power_preference = wgpu::PowerPreference::LowPower;
                    if processor {
                        new.native_adapter_selector = Some(Arc::new(|adapters, surface| {
                            adapters
                                .iter()
                                .find(|a| a.get_info().device_type == wgpu::DeviceType::Cpu && surface.is_none_or(|s| a.is_surface_supported(s)))
                                .cloned()
                                .ok_or_else(|| "this system has no renderer that works on the processor alone".to_string())
                        }));
                    }
                }
            }
        }
    }
}

fn ways(software: bool) -> &'static [Way] {
    match (software, cfg!(windows)) {
        (false, _) => &[Way::OpenGl, Way::Other { processor: false }],
        // Windows has no OpenGL on the processor worth the name, but always has the other.
        (true, true) => &[Way::Other { processor: true }],
        // Mesa has both: `prepare` has already told its OpenGL to leave the card alone.
        (true, false) => &[Way::OpenGl, Way::Other { processor: true }],
    }
}

/// Opens the window and runs the program until it is closed. `options` is
/// asked afresh for every way that is tried. An error is every way's own
/// account of why it could not start, one per line.
pub fn open(app_id: &str, options: &dyn Fn() -> eframe::NativeOptions, opts: Options, software: bool) -> Result<(), String> {
    // The program's start-up choices are used up by the window that opens; a
    // way of drawing that fails before that leaves them for the next one.
    let waiting = Rc::new(RefCell::new(Some(opts)));
    let mut failures: Vec<String> = Vec::new();
    for &way in ways(software) {
        let mut native = options();
        way.set(&mut native);
        let taken = waiting.clone();
        let creator: eframe::AppCreator<'_> = Box::new(move |cc| {
            let opts = taken.borrow_mut().take().ok_or("the window was opened twice")?;
            Ok(Box::new(App::new(cc, opts)))
        });
        // Some refusals of a graphics driver surface as a panic inside the libraries.
        let failure = match catch_unwind(AssertUnwindSafe(|| eframe::run_native(app_id, native, creator))) {
            Ok(Ok(())) => return Ok(()),
            Ok(Err(error)) => error.to_string(),
            Err(panic) => panic.downcast_ref::<String>().cloned().or_else(|| panic.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_else(|| "it stopped without saying why".to_string()),
        };
        let failure = format!("{}: {}", way.name(), brief(&failure));
        // The window had opened: what went wrong later is not for another way of drawing to mend.
        if waiting.borrow().is_none() {
            return Err(failure);
        }
        eprintln!("blitz: {failure}");
        failures.push(failure);
    }

    // Linux: once more with the graphics card left out. That has to be decided
    // before the graphics libraries are loaded, hence the fresh start.
    #[cfg(unix)]
    if !software {
        use std::os::unix::process::CommandExt;
        if let Ok(program) = std::env::current_exe() {
            eprintln!("blitz: starting again to draw on the processor");
            // Closes what the first start had claimed (the single-window listener).
            drop(waiting.borrow_mut().take());
            let error = std::process::Command::new(program).args(std::env::args_os().skip(1)).arg("--software").exec();
            failures.push(format!("starting again: {error}"));
        }
    }
    Err(failures.join("\n"))
}

/// What a library said went wrong, cut down to what a person can read: its
/// first line, without the dump of settings some of them add in braces.
fn brief(said: &str) -> String {
    let line = said.trim().lines().next().unwrap_or("");
    let line = line.split('{').next().unwrap_or(line).trim_end_matches([' ', ':']);
    match line.char_indices().nth(200) {
        Some((cut, _)) => format!("{}...", &line[..cut]),
        None => line.to_string(),
    }
}

/// What is drawing the window, for the settings screen: "OpenGL: Intel UHD Graphics".
pub fn describe(cc: &eframe::CreationContext<'_>) -> String {
    if let Some(state) = &cc.wgpu_render_state {
        let info = state.adapter.get_info();
        let interface = match info.backend {
            wgpu::Backend::Dx12 => "Direct3D 12",
            wgpu::Backend::Vulkan => "Vulkan",
            wgpu::Backend::Gl => "OpenGL ES",
            wgpu::Backend::Metal => "Metal",
            _ => "the system",
        };
        return said(interface, &info.name, info.device_type == wgpu::DeviceType::Cpu);
    }
    if let Some(gl) = &cc.gl {
        use eframe::glow::HasContext;
        // SAFETY: the context is current while the window is being created, and
        // a context that could start at all answers this question.
        let name = unsafe { gl.get_parameter_string(eframe::glow::RENDERER) };
        let processor = ["llvmpipe", "softpipe", "swrast", "SwiftShader", "GDI Generic"].iter().any(|soft| name.contains(soft));
        return said("OpenGL", &name, processor);
    }
    String::new()
}

fn said(interface: &str, name: &str, processor: bool) -> String {
    // Mesa adds its build details in brackets: "llvmpipe (LLVM 17.0.6, 256 bits)".
    let name = name.split(" (").next().unwrap_or(name).trim();
    format!("{interface}: {name}{}", if processor { ", on the processor (no graphics card in use)" } else { "" })
}

/// No way of drawing worked: say so where the user will see it. A program
/// without a window has only the system's own message box left.
pub fn tell(failures: &str, quiet: bool) {
    let message = format!(
        "Blitz could not open its window: no way of drawing worked on this computer.\n\n{failures}\n\nInstalling or updating the graphics driver usually helps."
    );
    eprintln!("blitz: {message}");
    if quiet {
        return;
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
        let wide = |text: &str| text.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
        let (text, title) = (wide(&message), wide("Blitz"));
        // SAFETY: both strings end in a zero and live until the call returns.
        unsafe {
            MessageBoxW(std::ptr::null_mut(), text.as_ptr(), title.as_ptr(), MB_OK | MB_ICONERROR);
        }
    }
    #[cfg(unix)]
    {
        // Whichever of the desktop's own message boxes is installed; they draw without OpenGL.
        let boxes: [(&str, &[&str]); 3] = [("zenity", &["--error", "--title=Blitz", "--no-markup", "--text"]), ("kdialog", &["--title", "Blitz", "--error"]), ("xmessage", &["-center"])];
        for (program, args) in boxes {
            if std::process::Command::new(program).args(args).arg(&message).status().is_ok() {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_order_of_trying() {
        // OpenGL first, and the card is still welcome on the second try.
        assert_eq!(ways(false), [Way::OpenGl, Way::Other { processor: false }]);
        // Asked to leave the card alone, no way that could use it is tried.
        for &way in ways(true) {
            assert!(matches!(way, Way::Other { processor: true }) || (way == Way::OpenGl && cfg!(unix)));
        }
        assert!(!ways(true).is_empty());
    }

    #[test]
    fn each_way_asks_for_its_own_renderer() {
        let mut native = eframe::NativeOptions::default();
        Way::Other { processor: true }.set(&mut native);
        assert!(matches!(native.renderer, eframe::Renderer::Wgpu));
        let egui_wgpu::WgpuSetup::CreateNew(new) = &native.wgpu_options.wgpu_setup else { panic!("a new setup") };
        // With nothing to choose from, the choice says so instead of taking a graphics card.
        let choose = new.native_adapter_selector.as_ref().expect("a choice of its own");
        assert!(choose(&[], None).is_err());

        Way::OpenGl.set(&mut native);
        assert!(matches!(native.renderer, eframe::Renderer::Glow));
    }

    #[test]
    fn refusals_are_cut_to_a_readable_line() {
        assert_eq!(brief("Found no glutin configs matching the template: ConfigTemplate { color_buffer_type: Rgb { r_size: 8 }, num_samples: Some(200) }"), "Found no glutin configs matching the template: ConfigTemplate");
        assert_eq!(brief("WGPU error: Failed to create surface for any enabled backend: {}"), "WGPU error: Failed to create surface for any enabled backend");
        assert_eq!(brief("  first line\nsecond line"), "first line");
        assert_eq!(brief(&"é".repeat(300)).chars().count(), 203);
        assert_eq!(brief(""), "");
    }

    #[test]
    fn what_draws_in_plain_words() {
        assert_eq!(said("OpenGL", "Intel(R) UHD Graphics 630", false), "OpenGL: Intel(R) UHD Graphics 630");
        assert_eq!(said("OpenGL", "llvmpipe (LLVM 17.0.6, 256 bits)", true), "OpenGL: llvmpipe, on the processor (no graphics card in use)");
        assert_eq!(said("Direct3D 12", "Microsoft Basic Render Driver", true), "Direct3D 12: Microsoft Basic Render Driver, on the processor (no graphics card in use)");
    }
}
