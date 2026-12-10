//! Small vector icons painted straight onto the canvas. No icon font, no
//! image decoding, no per-file shell lookups: an icon costs a few triangles.
//! All coordinates are on a 16x16 grid scaled to the target rect.

use eframe::egui::{Color32, Painter, Pos2, Rect, Shape, Stroke, StrokeKind, pos2, vec2};

use crate::fsx::Kind;
use crate::platform::PlaceIcon;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Glyph {
    Back,
    Forward,
    Up,
    Refresh,
    Plus,
    Close,
    Search,
    Chevron,
    SortUp,
    SortDown,
    Eye,
    Grid,
    Gear,
    Panel,
    Split,
}

struct Grid {
    rect: Rect,
    s: f32,
}

impl Grid {
    fn new(rect: Rect) -> Self {
        Grid { rect, s: rect.width() / 16.0 }
    }
    fn p(&self, x: f32, y: f32) -> Pos2 {
        self.rect.min + vec2(x, y) * self.s
    }
    fn r(&self, x0: f32, y0: f32, x1: f32, y1: f32) -> Rect {
        Rect::from_min_max(self.p(x0, y0), self.p(x1, y1))
    }
    fn w(&self, width: f32) -> f32 {
        (width * self.s).max(1.0)
    }
}

fn poly(p: &Painter, g: &Grid, pts: &[(f32, f32)], stroke: Stroke) {
    let pts: Vec<Pos2> = pts.iter().map(|&(x, y)| g.p(x, y)).collect();
    p.add(Shape::line(pts, stroke));
}

fn filled(p: &Painter, g: &Grid, pts: &[(f32, f32)], color: Color32) {
    let pts: Vec<Pos2> = pts.iter().map(|&(x, y)| g.p(x, y)).collect();
    p.add(Shape::convex_polygon(pts, color, Stroke::NONE));
}

fn arc(g: &Grid, cx: f32, cy: f32, r: f32, from_deg: f32, to_deg: f32) -> Vec<Pos2> {
    let steps = 20;
    (0..=steps)
        .map(|i| {
            let a = (from_deg + (to_deg - from_deg) * i as f32 / steps as f32).to_radians();
            g.p(cx + r * a.cos(), cy + r * a.sin())
        })
        .collect()
}

pub fn glyph(p: &Painter, glyph: Glyph, rect: Rect, color: Color32) {
    let g = Grid::new(rect);
    let st = Stroke::new(g.w(1.5), color);
    match glyph {
        Glyph::Back => {
            poly(p, &g, &[(13.0, 8.0), (3.5, 8.0)], st);
            poly(p, &g, &[(7.5, 3.5), (3.0, 8.0), (7.5, 12.5)], st);
        }
        Glyph::Forward => {
            poly(p, &g, &[(3.0, 8.0), (12.5, 8.0)], st);
            poly(p, &g, &[(8.5, 3.5), (13.0, 8.0), (8.5, 12.5)], st);
        }
        Glyph::Up => {
            poly(p, &g, &[(8.0, 13.0), (8.0, 3.5)], st);
            poly(p, &g, &[(3.5, 7.5), (8.0, 3.0), (12.5, 7.5)], st);
        }
        Glyph::Refresh => {
            p.add(Shape::line(arc(&g, 8.0, 8.0, 5.0, -50.0, 250.0), st));
            filled(p, &g, &[(9.2, 1.2), (13.6, 3.4), (9.6, 6.2)], color);
        }
        Glyph::Plus => {
            poly(p, &g, &[(8.0, 3.5), (8.0, 12.5)], st);
            poly(p, &g, &[(3.5, 8.0), (12.5, 8.0)], st);
        }
        Glyph::Close => {
            poly(p, &g, &[(4.5, 4.5), (11.5, 11.5)], st);
            poly(p, &g, &[(11.5, 4.5), (4.5, 11.5)], st);
        }
        Glyph::Search => {
            p.circle_stroke(g.p(7.0, 7.0), 4.2 * g.s, st);
            poly(p, &g, &[(10.2, 10.2), (13.5, 13.5)], st);
        }
        Glyph::Chevron => poly(p, &g, &[(6.0, 4.5), (9.5, 8.0), (6.0, 11.5)], Stroke::new(g.w(1.2), color)),
        Glyph::SortUp => filled(p, &g, &[(8.0, 5.5), (11.5, 10.5), (4.5, 10.5)], color),
        Glyph::SortDown => filled(p, &g, &[(4.5, 5.5), (11.5, 5.5), (8.0, 10.5)], color),
        Glyph::Eye => {
            let mut top = arc(&g, 8.0, 12.0, 7.2, 214.0, 326.0);
            let mut bottom = arc(&g, 8.0, 4.0, 7.2, 34.0, 146.0);
            top.append(&mut bottom);
            p.add(Shape::closed_line(top, Stroke::new(g.w(1.3), color)));
            p.circle_filled(g.p(8.0, 8.0), 1.9 * g.s, color);
        }
        Glyph::Gear => {
            p.circle_stroke(g.p(8.0, 8.0), 2.3 * g.s, st);
            p.circle_stroke(g.p(8.0, 8.0), 5.0 * g.s, Stroke::new(g.w(1.3), color));
            for k in 0..8 {
                let a = (k as f32 * 45.0).to_radians();
                let (c, s) = (a.cos(), a.sin());
                poly(p, &g, &[(8.0 + 5.0 * c, 8.0 + 5.0 * s), (8.0 + 7.0 * c, 8.0 + 7.0 * s)], Stroke::new(g.w(1.8), color));
            }
        }
        Glyph::Panel => {
            p.rect_stroke(g.r(2.0, 3.0, 14.0, 13.0), 1.5 * g.s, Stroke::new(g.w(1.3), color), StrokeKind::Inside);
            p.rect_filled(g.r(9.5, 4.2, 12.8, 11.8), 0.6 * g.s, color);
        }
        Glyph::Split => {
            p.rect_stroke(g.r(1.5, 3.0, 7.3, 13.0), 1.2 * g.s, Stroke::new(g.w(1.3), color), StrokeKind::Inside);
            p.rect_stroke(g.r(8.7, 3.0, 14.5, 13.0), 1.2 * g.s, Stroke::new(g.w(1.3), color), StrokeKind::Inside);
        }
        Glyph::Grid => {
            for (x, y) in [(2.5, 2.5), (9.0, 2.5), (2.5, 9.0), (9.0, 9.0)] {
                p.rect_stroke(g.r(x, y, x + 4.5, y + 4.5), 1.0 * g.s, Stroke::new(g.w(1.3), color), StrokeKind::Inside);
            }
        }
    }
}

fn folder(p: &Painter, g: &Grid, back: Color32, front: Color32) {
    // Tab and back panel, then the lighter front panel.
    p.rect_filled(g.r(1.5, 2.5, 7.5, 6.0), 1.2 * g.s, back);
    p.rect_filled(g.r(1.5, 4.0, 14.5, 13.5), 1.5 * g.s, back);
    p.rect_filled(g.r(1.5, 5.8, 14.5, 13.5), 1.5 * g.s, front);
}

fn page(p: &Painter, g: &Grid, paper: Color32, edge: Color32, accent: Color32) {
    let outline = [(3.0, 1.5), (9.5, 1.5), (13.0, 5.0), (13.0, 14.5), (3.0, 14.5)];
    filled(p, g, &outline, paper);
    let pts: Vec<Pos2> = outline.iter().map(|&(x, y)| g.p(x, y)).collect();
    p.add(Shape::closed_line(pts, Stroke::new(g.w(1.0), edge)));
    poly(p, g, &[(9.5, 1.5), (9.5, 5.0), (13.0, 5.0)], Stroke::new(g.w(1.0), edge));
    // A coloured band hints at the file type.
    p.rect_filled(g.r(5.0, 9.5, 11.0, 12.0), 0.8 * g.s, accent);
}

fn drive(p: &Painter, g: &Grid, color: Color32, led: Color32) {
    p.rect_stroke(g.r(1.5, 4.5, 14.5, 11.5), 2.0 * g.s, Stroke::new(g.w(1.3), color), StrokeKind::Inside);
    p.circle_filled(g.p(11.5, 8.0), 1.1 * g.s, led);
    poly(p, g, &[(4.0, 8.0), (8.0, 8.0)], Stroke::new(g.w(1.3), color));
}

/// Icon for a row in the file list.
pub fn file(p: &Painter, kind: Kind, rect: Rect, dark: bool, faded: bool) {
    let g = Grid::new(rect);
    let fade = |c: Color32| if faded { c.gamma_multiply(0.45) } else { c };
    match kind {
        Kind::Folder => folder(p, &g, fade(Color32::from_rgb(0xD9, 0x9A, 0x1E)), fade(Color32::from_rgb(0xF6, 0xC4, 0x4F))),
        Kind::Drive => {
            let c = if dark { Color32::from_gray(200) } else { Color32::from_gray(80) };
            drive(p, &g, fade(c), fade(Color32::from_rgb(0x4C, 0xC3, 0x6B)));
        }
        _ => {
            let accent = match kind {
                Kind::Image => Color32::from_rgb(0x3F, 0xB9, 0x8A),
                Kind::Video => Color32::from_rgb(0xD6, 0x5A, 0x8C),
                Kind::Audio => Color32::from_rgb(0xB0, 0x6C, 0xE0),
                Kind::Archive => Color32::from_rgb(0xD9, 0x9A, 0x1E),
                Kind::Code => Color32::from_rgb(0x4C, 0x8D, 0xF6),
                Kind::Doc => Color32::from_rgb(0xE0, 0x5A, 0x4B),
                Kind::Exec => Color32::from_rgb(0x2F, 0xA9, 0xC9),
                Kind::Text => Color32::from_gray(if dark { 150 } else { 140 }),
                _ => Color32::from_gray(if dark { 95 } else { 200 }),
            };
            let (paper, edge) = if dark {
                (Color32::from_gray(52), Color32::from_gray(120))
            } else {
                (Color32::WHITE, Color32::from_gray(150))
            };
            page(p, &g, fade(paper), fade(edge), fade(accent));
        }
    }
}

/// Icon for a sidebar entry.
pub fn place(p: &Painter, icon: PlaceIcon, rect: Rect, color: Color32, accent: Color32) {
    let g = Grid::new(rect);
    let st = Stroke::new(g.w(1.3), color);
    match icon {
        PlaceIcon::Home => {
            poly(p, &g, &[(1.8, 8.2), (8.0, 2.5), (14.2, 8.2)], st);
            poly(p, &g, &[(3.8, 7.0), (3.8, 13.5), (12.2, 13.5), (12.2, 7.0)], st);
            poly(p, &g, &[(6.8, 13.5), (6.8, 9.8), (9.2, 9.8), (9.2, 13.5)], st);
        }
        PlaceIcon::Desktop | PlaceIcon::Computer => {
            p.rect_stroke(g.r(1.5, 2.5, 14.5, 10.8), 1.2 * g.s, st, StrokeKind::Inside);
            poly(p, &g, &[(8.0, 10.8), (8.0, 13.3)], st);
            poly(p, &g, &[(5.0, 13.5), (11.0, 13.5)], st);
            if icon == PlaceIcon::Computer {
                p.rect_filled(g.r(3.6, 4.6, 12.4, 8.7), 0.4 * g.s, accent.gamma_multiply(0.75));
            }
        }
        PlaceIcon::Documents => {
            poly(p, &g, &[(9.5, 1.8), (3.5, 1.8), (3.5, 14.2), (12.5, 14.2), (12.5, 4.8), (9.5, 1.8)], st);
            let thin = Stroke::new(g.w(1.1), color);
            poly(p, &g, &[(5.8, 7.0), (10.2, 7.0)], thin);
            poly(p, &g, &[(5.8, 9.2), (10.2, 9.2)], thin);
            poly(p, &g, &[(5.8, 11.4), (8.6, 11.4)], thin);
        }
        PlaceIcon::Downloads => {
            poly(p, &g, &[(8.0, 2.0), (8.0, 10.0)], st);
            poly(p, &g, &[(4.4, 6.6), (8.0, 10.2), (11.6, 6.6)], st);
            poly(p, &g, &[(3.0, 13.5), (13.0, 13.5)], st);
        }
        PlaceIcon::Music => {
            p.circle_filled(g.p(5.2, 11.8), 2.1 * g.s, color);
            poly(p, &g, &[(7.0, 11.8), (7.0, 3.0), (12.5, 4.4), (12.5, 6.4)], st);
        }
        PlaceIcon::Pictures => {
            p.rect_stroke(g.r(1.8, 3.0, 14.2, 13.0), 1.2 * g.s, st, StrokeKind::Inside);
            poly(p, &g, &[(3.2, 11.6), (6.6, 7.8), (9.0, 10.2), (10.6, 8.8), (12.8, 11.6)], st);
            p.circle_filled(g.p(11.0, 6.0), 1.0 * g.s, color);
        }
        PlaceIcon::Videos => {
            p.rect_stroke(g.r(1.8, 3.0, 14.2, 13.0), 1.2 * g.s, st, StrokeKind::Inside);
            filled(p, &g, &[(6.6, 5.6), (10.6, 8.0), (6.6, 10.4)], color);
        }
        PlaceIcon::Drive => drive(p, &g, color, accent),
        PlaceIcon::Removable => {
            p.rect_stroke(g.r(4.5, 5.5, 11.5, 14.2), 1.0 * g.s, st, StrokeKind::Inside);
            p.rect_stroke(g.r(6.0, 1.8, 10.0, 5.6), 0.5 * g.s, st, StrokeKind::Inside);
        }
        PlaceIcon::Network => {
            p.circle_stroke(g.p(8.0, 8.0), 5.8 * g.s, st);
            poly(p, &g, &[(2.2, 8.0), (13.8, 8.0)], st);
            p.add(Shape::line(arc(&g, 4.6, 8.0, 6.7, -60.0, 60.0), st));
            p.add(Shape::line(arc(&g, 11.4, 8.0, 6.7, 120.0, 240.0), st));
        }
        PlaceIcon::Folder => folder(p, &g, Color32::from_rgb(0xD9, 0x9A, 0x1E), Color32::from_rgb(0xF6, 0xC4, 0x4F)),
        PlaceIcon::Cloud => cloud(p, &g, st),
        PlaceIcon::Linux => {
            p.rect_stroke(g.r(1.5, 2.8, 14.5, 13.2), 1.6 * g.s, st, StrokeKind::Inside);
            poly(p, &g, &[(4.2, 6.0), (6.8, 8.0), (4.2, 10.0)], Stroke::new(g.w(1.3), accent));
            poly(p, &g, &[(8.2, 10.4), (11.6, 10.4)], st);
        }
    }
}

/// A plain folder icon for places that have no dedicated pictogram.
#[allow(dead_code)]
pub fn folder_icon(p: &Painter, rect: Rect) {
    let g = Grid::new(rect);
    folder(p, &g, Color32::from_rgb(0xD9, 0x9A, 0x1E), Color32::from_rgb(0xF6, 0xC4, 0x4F));
}

/// Centers a square icon box of `size` inside `rect`, snapped to whole pixels.
pub fn centered(rect: Rect, size: f32) -> Rect {
    let c = rect.center();
    let min = pos2((c.x - size / 2.0).round(), (c.y - size / 2.0).round());
    Rect::from_min_size(min, vec2(size, size))
}

/// The colour that stands for a kind of file (size map tiles, type bands).
pub fn kind_color(kind: Kind, dark: bool) -> Color32 {
    match kind {
        Kind::Folder | Kind::Drive => Color32::from_rgb(0xE8, 0xB0, 0x38),
        Kind::Image => Color32::from_rgb(0x3F, 0xB9, 0x8A),
        Kind::Video => Color32::from_rgb(0xD6, 0x5A, 0x8C),
        Kind::Audio => Color32::from_rgb(0xB0, 0x6C, 0xE0),
        Kind::Archive => Color32::from_rgb(0xD9, 0x9A, 0x1E),
        Kind::Code => Color32::from_rgb(0x4C, 0x8D, 0xF6),
        Kind::Doc => Color32::from_rgb(0xE0, 0x5A, 0x4B),
        Kind::Exec => Color32::from_rgb(0x2F, 0xA9, 0xC9),
        Kind::Text | Kind::Other => Color32::from_gray(if dark { 150 } else { 135 }),
    }
}

fn cloud(p: &Painter, g: &Grid, stroke: Stroke) {
    // Three bumps over a flat base.
    let mut outline = arc(g, 5.0, 9.6, 2.9, 90.0, 270.0);
    outline.extend(arc(g, 7.6, 6.9, 3.1, 200.0, 330.0));
    outline.extend(arc(g, 11.2, 9.4, 3.1, 275.0, 450.0));
    p.add(Shape::closed_line(outline, stroke));
}

/// A small mark for how a file stands with its cloud: a coloured disc with a
/// sign in it. The colour carries the meaning at the size of a list row,
/// where the sign is only a few pixels.
pub fn sync_badge(p: &Painter, corner: Rect, state: crate::cloud::State, dark: bool, accent: Color32, backdrop: Color32) {
    use crate::cloud::State;
    // Not on this computer: the same cloud a file gets on Windows.
    if state == State::Online {
        return online_badge(p, corner, accent, backdrop);
    }
    let color = match (state, dark) {
        (State::Synced, true) => Color32::from_rgb(0x3F, 0xB9, 0x6B),
        (State::Synced, false) => Color32::from_rgb(0x1E, 0x9A, 0x4F),
        (State::Syncing, true) => Color32::from_rgb(0x4C, 0x9A, 0xF0),
        (State::Syncing, false) => Color32::from_rgb(0x1F, 0x78, 0xD8),
        (State::Error, true) => Color32::from_rgb(0xE5, 0x5B, 0x5B),
        (State::Error, false) => Color32::from_rgb(0xD0, 0x3A, 0x3A),
        (_, true) => Color32::from_rgb(0x8A, 0x8F, 0x98),
        (_, false) => Color32::from_rgb(0x7A, 0x80, 0x8A),
    };
    let center = corner.center();
    p.circle_filled(center, corner.width() * 0.62, backdrop);
    p.circle_filled(center, corner.width() * 0.5, color);
    let g = Grid::new(corner);
    let st = Stroke::new(g.w(1.9), Color32::WHITE);
    match state {
        State::Synced => poly(p, &g, &[(4.6, 8.4), (7.0, 10.7), (11.4, 5.6)], st),
        State::Syncing => {
            // Two arrows chasing each other round.
            p.add(Shape::line(arc(&g, 8.0, 8.0, 3.3, 200.0, 330.0), st));
            p.add(Shape::line(arc(&g, 8.0, 8.0, 3.3, 20.0, 150.0), st));
            filled(p, &g, &[(9.6, 3.6), (12.9, 5.2), (10.0, 7.4)], Color32::WHITE);
            filled(p, &g, &[(6.4, 12.4), (3.1, 10.8), (6.0, 8.6)], Color32::WHITE);
        }
        State::Paused => {
            poly(p, &g, &[(6.2, 5.0), (6.2, 11.0)], st);
            poly(p, &g, &[(9.8, 5.0), (9.8, 11.0)], st);
        }
        State::Ignored => poly(p, &g, &[(4.8, 8.0), (11.2, 8.0)], st),
        State::Error => {
            poly(p, &g, &[(8.0, 3.8), (8.0, 8.8)], st);
            p.circle_filled(g.p(8.0, 11.6), g.w(1.1), Color32::WHITE);
        }
        State::Online => {}
    }
}

/// A small cloud mark for files that are stored online and not downloaded.
pub fn online_badge(p: &Painter, corner: Rect, color: Color32, backdrop: Color32) {
    p.circle_filled(corner.center(), corner.width() * 0.62, backdrop);
    let g = Grid::new(corner);
    cloud(p, &g, Stroke::new(g.w(1.6), color));
}
