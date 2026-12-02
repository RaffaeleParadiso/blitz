//! Font setup. Startup loads at most one small system font so the first
//! frame appears quickly; the large CJK / symbol fallbacks are only read
//! (on a worker thread) once a file name actually needs them.

use std::path::PathBuf;
use std::sync::Arc;

use eframe::egui::{Context, FontData, FontDefinitions, FontFamily};

fn windows_fonts_dir() -> PathBuf {
    let windir = std::env::var_os("WINDIR").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    windir.join("Fonts")
}

/// The UI font: the platform's own where we can find it.
fn base_candidates() -> Vec<PathBuf> {
    if cfg!(windows) {
        vec![windows_fonts_dir().join("segoeui.ttf")]
    } else {
        [
            "/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf",
            "/usr/share/fonts/noto/NotoSans-Regular.ttf",
            "/usr/share/fonts/google-noto/NotoSans-Regular.ttf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
            "/usr/share/fonts/TTF/DejaVuSans.ttf",
            "/usr/share/fonts/dejavu-sans-fonts/DejaVuSans.ttf",
            "/mnt/c/Windows/Fonts/segoeui.ttf",
        ]
        .iter()
        .map(PathBuf::from)
        .collect()
    }
}

/// Fallback groups; the first font found in each group is used.
fn wide_candidates() -> Vec<Vec<PathBuf>> {
    let groups: Vec<Vec<String>> = if cfg!(windows) {
        let d = windows_fonts_dir();
        let f = |n: &str| d.join(n).to_string_lossy().into_owned();
        vec![
            vec![f("msyh.ttc"), f("meiryo.ttc"), f("simsun.ttc")],
            vec![f("malgun.ttf")],
            vec![f("seguisym.ttf")],
            vec![f("LeelawUI.ttf")],
            vec![f("Nirmala.ttc"), f("Nirmala.ttf")],
        ]
    } else {
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        vec![
            s(&[
                "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
                "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
                "/usr/share/fonts/google-noto-cjk/NotoSansCJK-Regular.ttc",
                "/usr/share/fonts/truetype/wqy/wqy-microhei.ttc",
                "/usr/share/fonts/truetype/droid/DroidSansFallbackFull.ttf",
                "/mnt/c/Windows/Fonts/msyh.ttc",
            ]),
            s(&["/mnt/c/Windows/Fonts/malgun.ttf"]),
            s(&["/usr/share/fonts/truetype/noto/NotoSansSymbols2-Regular.ttf", "/mnt/c/Windows/Fonts/seguisym.ttf"]),
        ]
    };
    groups.into_iter().map(|g| g.into_iter().map(PathBuf::from).collect()).collect()
}

fn definitions(with_wide: bool) -> FontDefinitions {
    let mut defs = FontDefinitions::default();
    if let Some(bytes) = base_candidates().into_iter().find_map(|p| std::fs::read(p).ok()) {
        defs.font_data.insert("ui".to_owned(), Arc::new(FontData::from_owned(bytes)));
        defs.families.entry(FontFamily::Proportional).or_default().insert(0, "ui".to_owned());
    }
    if with_wide {
        for (i, group) in wide_candidates().into_iter().enumerate() {
            let Some(bytes) = group.into_iter().find_map(|p| std::fs::read(p).ok()) else { continue };
            let name = format!("wide{i}");
            defs.font_data.insert(name.clone(), Arc::new(FontData::from_owned(bytes)));
            defs.families.entry(FontFamily::Proportional).or_default().push(name.clone());
            defs.families.entry(FontFamily::Monospace).or_default().push(name);
        }
    }
    defs
}

pub fn install_base(ctx: &Context) {
    ctx.set_fonts(definitions(false));
}

/// Adds the wide-script fallbacks without blocking the UI.
pub fn load_wide(ctx: Context) {
    std::thread::Builder::new()
        .name("fonts".into())
        .spawn(move || {
            ctx.set_fonts(definitions(true));
            ctx.request_repaint();
        })
        .ok();
}
