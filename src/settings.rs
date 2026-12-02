//! Preferences remembered between runs. They are stored as a few
//! `key=value` lines inside the app's storage file, next to the window
//! geometry that the windowing layer saves for us.

use crate::fsx::SortKey;

pub const STORAGE_KEY: &str = "blitz-settings";

pub const ICON_MIN: f32 = 48.0;
pub const ICON_MAX: f32 = 256.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ViewMode {
    Details,
    Icons,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Settings {
    pub show_hidden: bool,
    /// Widths of the Date, Type and Size columns.
    pub col_w: [f32; 3],
    pub view: ViewMode,
    pub icon_size: f32,
    pub sort: SortKey,
    pub asc: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            show_hidden: false,
            col_w: [150.0, 150.0, 90.0],
            view: ViewMode::Details,
            icon_size: 96.0,
            sort: SortKey::Name,
            asc: true,
        }
    }
}

impl Settings {
    /// Reads settings, keeping the default for anything missing or malformed.
    pub fn parse(text: &str) -> Self {
        let mut s = Settings::default();
        for line in text.lines() {
            let Some((key, value)) = line.split_once('=') else { continue };
            let value = value.trim();
            match key.trim() {
                "show_hidden" => s.show_hidden = value == "true",
                "columns" => {
                    let w: Vec<f32> = value.split(',').filter_map(|x| x.trim().parse().ok()).collect();
                    if let [a, b, c] = w[..] {
                        s.col_w = [a.clamp(60.0, 420.0), b.clamp(60.0, 420.0), c.clamp(60.0, 420.0)];
                    }
                }
                "view" => s.view = if value == "icons" { ViewMode::Icons } else { ViewMode::Details },
                "icon_size" => {
                    if let Ok(v) = value.parse::<f32>() {
                        s.icon_size = v.clamp(ICON_MIN, ICON_MAX);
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
                "ascending" => s.asc = value == "true",
                _ => {}
            }
        }
        s
    }

    pub fn to_text(&self) -> String {
        let sort = match self.sort {
            SortKey::Name => "name",
            SortKey::Modified => "modified",
            SortKey::Type => "type",
            SortKey::Size => "size",
        };
        format!(
            "show_hidden={}\ncolumns={},{},{}\nview={}\nicon_size={}\nsort={}\nascending={}\n",
            self.show_hidden,
            self.col_w[0],
            self.col_w[1],
            self.col_w[2],
            if self.view == ViewMode::Icons { "icons" } else { "details" },
            self.icon_size,
            sort,
            self.asc,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let s = Settings {
            show_hidden: true,
            col_w: [120.0, 200.5, 75.0],
            view: ViewMode::Icons,
            icon_size: 128.0,
            sort: SortKey::Size,
            asc: false,
        };
        assert_eq!(Settings::parse(&s.to_text()), s);
    }

    #[test]
    fn tolerates_garbage() {
        let s = Settings::parse("nonsense\ncolumns=1,2\nicon_size=99999\nview=icons\nsort=???\n");
        assert_eq!(s.col_w, Settings::default().col_w);
        assert_eq!(s.icon_size, ICON_MAX);
        assert_eq!(s.view, ViewMode::Icons);
        assert_eq!(s.sort, SortKey::Name);
    }
}
