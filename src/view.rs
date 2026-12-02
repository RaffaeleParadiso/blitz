//! Everything that draws. The file list is fully virtualised and painted by
//! hand: one interactive rectangle for the whole list, and only the rows that
//! are on screen get laid out, so a folder with a million files costs the
//! same per frame as one with ten.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use eframe::egui::text::{CCursor, CCursorRange, LayoutJob, TextWrapping};
use eframe::egui::{
    self, Align, Align2, Button, CentralPanel, Color32, Context, CornerRadius, CursorIcon, FontId, Frame, Galley, Key,
    Margin, Modal, Painter, PointerButton, Pos2, Rect, ScrollArea, Sense, SidePanel, Stroke, StrokeKind,
    TextEdit, TextStyle, Theme, TopBottomPanel, Ui, Vec2, pos2, vec2,
};

use crate::app::{Action, App, Band, Dialog, DragState, Pal, address_id, bulk_id, rename_id, search_id, start_folder_id, text_focused};
use crate::fsx::{self, SortKey};
use crate::icons::{self, Glyph};
use crate::ops::Clash;
use crate::platform::{self, Place, PlaceIcon};
use crate::preview::{Content, Subject};
use crate::settings::{ACCENTS, DateStyle, Density, Settings, StartIn, ThemeChoice, ViewMode};
use crate::tab::{Rename, Tab};
use crate::thumbs;

const HEADER_H: f32 = 28.0;
/// Space kept free on the right of the columns for the scroll bar.
const SCROLL_W: f32 = 14.0;

pub fn setup_style(ctx: &Context, accent: [u8; 3]) {
    for theme in [Theme::Dark, Theme::Light] {
        let pal = Pal::new(theme == Theme::Dark, accent);
        ctx.style_mut_of(theme, |s| {
            s.text_styles.insert(TextStyle::Body, FontId::proportional(13.5));
            s.text_styles.insert(TextStyle::Button, FontId::proportional(13.5));
            s.text_styles.insert(TextStyle::Small, FontId::proportional(11.5));
            s.text_styles.insert(TextStyle::Heading, FontId::proportional(17.0));
            s.spacing.item_spacing = vec2(6.0, 4.0);
            s.spacing.button_padding = vec2(9.0, 4.0);
            s.spacing.menu_margin = Margin::same(6);
            s.spacing.scroll = egui::style::ScrollStyle::solid();
            s.spacing.scroll.bar_width = 8.0;
            s.spacing.scroll.bar_inner_margin = 3.0;
            s.spacing.scroll.bar_outer_margin = 2.0;
            s.interaction.selectable_labels = false;
            s.animation_time = 0.06;

            let v = &mut s.visuals;
            v.panel_fill = pal.panel;
            v.window_fill = pal.panel;
            v.extreme_bg_color = pal.field;
            v.window_stroke = Stroke::new(1.0, pal.border);
            v.window_corner_radius = CornerRadius::same(10);
            v.menu_corner_radius = CornerRadius::same(8);
            v.selection.bg_fill = pal.accent.gamma_multiply(if pal.dark { 0.45 } else { 0.30 });
            v.selection.stroke = Stroke::new(1.0, pal.accent);
            v.hyperlink_color = pal.accent;
            v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, pal.border);
            v.widgets.noninteractive.fg_stroke = Stroke::new(1.0, pal.text);
            v.widgets.inactive.fg_stroke = Stroke::new(1.0, pal.text);
            v.widgets.inactive.weak_bg_fill = pal.hover;
            v.widgets.inactive.bg_fill = pal.hover;
            // Keeps unticked checkboxes and idle buttons visible against the panel.
            v.widgets.inactive.bg_stroke = Stroke::new(1.0, pal.border);
            v.widgets.hovered.weak_bg_fill = pal.sel;
            v.widgets.hovered.bg_stroke = Stroke::NONE;
            v.widgets.active.weak_bg_fill = pal.sel;
            for w in [
                &mut v.widgets.noninteractive,
                &mut v.widgets.inactive,
                &mut v.widgets.hovered,
                &mut v.widgets.active,
                &mut v.widgets.open,
            ] {
                w.corner_radius = CornerRadius::same(6);
            }
        });
    }
}

/// Lays out one line of text, cut off with an ellipsis at `max_w`.
fn elided(p: &Painter, text: &str, font: FontId, color: Color32, max_w: f32) -> Arc<Galley> {
    let mut job = LayoutJob::simple_singleline(text.to_owned(), font, color);
    job.wrap = TextWrapping::truncate_at_width(max_w.max(0.0));
    p.layout_job(job)
}

/// Paints one line of elided text vertically centred in `rect`. Returns its width.
fn text_in(p: &Painter, rect: Rect, text: &str, font: FontId, color: Color32, right_aligned: bool) -> f32 {
    let galley = elided(p, text, font, color, rect.width());
    let size = galley.size();
    let x = if right_aligned { rect.right() - size.x } else { rect.left() };
    p.galley(pos2(x, (rect.center().y - size.y / 2.0).round()), galley, color);
    size.x
}

/// Places a text field at an exact rectangle without disturbing the layout
/// of the surrounding widgets.
fn put_edit(ui: &mut Ui, rect: Rect, edit: TextEdit<'_>) -> egui::Response {
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
    child.put(rect, edit)
}

/// A right-aligned row of dialog buttons.
fn button_row(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    ui.add_space(8.0);
    ui.allocate_ui_with_layout(vec2(ui.available_width(), 28.0), egui::Layout::right_to_left(Align::Center), add);
}

fn icon_button(ui: &mut Ui, pal: &Pal, glyph: Glyph, enabled: bool, tip: &str) -> bool {
    let (rect, resp) = ui.allocate_exact_size(vec2(30.0, 28.0), if enabled { Sense::click() } else { Sense::hover() });
    if enabled && resp.hovered() {
        ui.painter().rect_filled(rect, 6.0, if resp.is_pointer_button_down_on() { pal.sel } else { pal.hover });
    }
    icons::glyph(ui.painter(), glyph, icons::centered(rect, 16.0), if enabled { pal.text } else { pal.faint });
    resp.on_hover_text(tip).clicked()
}

pub fn draw(app: &mut App, ctx: &Context, pal: &Pal, actions: &mut Vec<Action>) {
    let plain = |fill: Color32| Frame::new().fill(fill);
    // Drop targets announce themselves while the panels are drawn.
    if let Some(drag) = &mut app.drag {
        drag.target = None;
    }

    TopBottomPanel::top("tabs")
        .exact_height(36.0)
        .frame(plain(pal.chrome))
        .show_separator_line(false)
        .show(ctx, |ui| tab_bar(app, ui, pal, actions));

    TopBottomPanel::top("toolbar")
        .exact_height(42.0)
        .frame(plain(pal.panel))
        .show_separator_line(false)
        .show(ctx, |ui| {
            toolbar(app, ui, pal, actions);
            let r = ui.max_rect();
            ui.painter().hline(r.x_range(), r.bottom() - 0.5, Stroke::new(1.0, pal.border));
        });

    TopBottomPanel::bottom("status")
        .exact_height(26.0)
        .frame(plain(pal.panel))
        .show_separator_line(false)
        .show(ctx, |ui| {
            let r = ui.max_rect();
            ui.painter().hline(r.x_range(), r.top() + 0.5, Stroke::new(1.0, pal.border));
            status_bar(app, ui, pal, actions);
        });

    SidePanel::left("sidebar")
        .resizable(true)
        .default_width(196.0)
        .width_range(150.0..=360.0)
        .frame(plain(pal.panel))
        .show_separator_line(false)
        .show(ctx, |ui| {
            let r = ui.max_rect();
            ui.painter().vline(r.right() - 0.5, r.y_range(), Stroke::new(1.0, pal.border));
            sidebar(app, ui, pal, actions);
        });

    if app.settings.preview {
        SidePanel::right("preview")
            .resizable(true)
            .default_width(320.0)
            .width_range(220.0..=720.0)
            .frame(plain(pal.panel))
            .show_separator_line(false)
            .show(ctx, |ui| preview_pane(app, ui, pal));
    }

    CentralPanel::default().frame(plain(pal.bg)).show(ctx, |ui| file_list(app, ui, pal, actions));

    drag_feedback(app, ctx, pal, actions);
    dialogs(app, ctx, pal, actions);
}

// ---------------------------------------------------------------------------
// Tab strip
// ---------------------------------------------------------------------------

fn tab_bar(app: &mut App, ui: &mut Ui, pal: &Pal, actions: &mut Vec<Action>) {
    let rect = ui.max_rect();
    let p = ui.painter().clone();
    let n = app.tabs.len();
    let plus_w = 34.0;
    let tab_w = ((rect.width() - plus_w - 16.0) / n as f32).clamp(64.0, 210.0);
    let mut x = rect.left() + 8.0;

    for (i, tab) in app.tabs.iter().enumerate() {
        let r = Rect::from_min_max(pos2(x, rect.top() + 6.0), pos2(x + tab_w - 2.0, rect.bottom()));
        let id = ui.id().with(("tab", tab.id));
        let resp = ui.interact(r, id, Sense::click());
        let close_r = Rect::from_center_size(pos2(r.right() - 15.0, r.center().y), vec2(18.0, 18.0));
        let close = ui.interact(close_r, id.with("close"), Sense::click());
        let active = i == app.active;
        let hot = resp.hovered() || close.hovered();
        // Files can be dropped on another tab to move them into its folder.
        let receiving = !active && tab.search.is_none() && drop_zone(&mut app.drag, ui, r, &tab.path);

        if receiving {
            p.rect_filled(r.shrink2(vec2(0.0, 2.0)), 6.0, pal.sel);
            p.rect_stroke(r.shrink2(vec2(0.0, 2.0)), 6.0, Stroke::new(1.5, pal.accent), StrokeKind::Inside);
        } else if active {
            p.rect_filled(r, CornerRadius { nw: 8, ne: 8, sw: 0, se: 0 }, pal.panel);
        } else if hot {
            p.rect_filled(r.shrink2(vec2(0.0, 2.0)), 6.0, pal.hover);
        }
        icons::folder_icon(&p, icons::centered(Rect::from_min_size(pos2(r.left() + 8.0, r.top()), vec2(18.0, r.height())), 14.0));
        let show_close = n > 1 && (active || hot);
        let text_r = Rect::from_min_max(pos2(r.left() + 30.0, r.top()), pos2(r.right() - if show_close { 28.0 } else { 8.0 }, r.bottom()));
        let color = if active { pal.text } else { pal.dim };
        let mut label = tab.title();
        if tab.search.is_some() {
            label = format!("Search in {label}");
        }
        text_in(&p, text_r, &label, FontId::proportional(13.0), color, false);
        if show_close {
            if close.hovered() {
                p.rect_filled(close_r, 5.0, if active { pal.hover } else { pal.sel });
            }
            icons::glyph(&p, Glyph::Close, icons::centered(close_r, 12.0), pal.dim);
        }

        if (close.clicked() && n > 1) || resp.middle_clicked() {
            actions.push(Action::CloseTab(i));
        } else if resp.clicked() {
            actions.push(Action::SwitchTab(i));
        }
        resp.on_hover_text(tab.path.to_string_lossy());
        x += tab_w;
    }

    let plus_r = Rect::from_center_size(pos2(x + 16.0, rect.center().y + 3.0), vec2(26.0, 24.0));
    let plus = ui.interact(plus_r, ui.id().with("new-tab"), Sense::click());
    if plus.hovered() {
        p.rect_filled(plus_r, 6.0, pal.hover);
    }
    icons::glyph(&p, Glyph::Plus, icons::centered(plus_r, 14.0), pal.dim);
    if plus.on_hover_text("New tab (Ctrl+T)").clicked() {
        actions.push(Action::NewTab);
    }
}

// ---------------------------------------------------------------------------
// Toolbar: navigation, address bar, search
// ---------------------------------------------------------------------------

fn toolbar(app: &mut App, ui: &mut Ui, pal: &Pal, actions: &mut Vec<Action>) {
    ui.horizontal_centered(|ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        ui.add_space(8.0);
        let (back, forward, up) = {
            let t = app.tab();
            (t.can_back(), t.can_forward(), t.can_up())
        };
        if icon_button(ui, pal, Glyph::Back, back, "Back (Alt+Left)") {
            actions.push(Action::Back);
        }
        if icon_button(ui, pal, Glyph::Forward, forward, "Forward (Alt+Right)") {
            actions.push(Action::Forward);
        }
        if icon_button(ui, pal, Glyph::Up, up, "Up one level (Alt+Up)") {
            actions.push(Action::Up);
        }
        if icon_button(ui, pal, Glyph::Refresh, true, "Refresh (F5)") {
            actions.push(Action::Refresh);
        }
        ui.add_space(6.0);

        let toggles_w = 130.0;
        let search_w = (ui.available_width() * 0.28).clamp(150.0, 280.0);
        let addr_w = (ui.available_width() - search_w - toggles_w - 22.0).max(80.0);
        address_bar(app, ui, pal, addr_w, actions);
        ui.add_space(8.0);
        search_box(app, ui, pal, search_w, actions);
        ui.add_space(4.0);

        // Details / icons switch.
        let icons_on = app.settings.view == ViewMode::Icons;
        let (r, resp) = ui.allocate_exact_size(vec2(30.0, 28.0), Sense::click());
        if icons_on {
            ui.painter().rect_filled(r, 6.0, pal.sel);
        } else if resp.hovered() {
            ui.painter().rect_filled(r, 6.0, pal.hover);
        }
        icons::glyph(ui.painter(), Glyph::Grid, icons::centered(r, 16.0), if icons_on { pal.accent } else { pal.dim });
        let tip = if icons_on { "Switch to details (Ctrl+1)" } else { "Switch to icons with thumbnails (Ctrl+2)" };
        if resp.on_hover_text(tip).clicked() {
            actions.push(Action::SetView(if icons_on { ViewMode::Details } else { ViewMode::Icons }));
        }

        // Hidden-files toggle.
        let (r, resp) = ui.allocate_exact_size(vec2(30.0, 28.0), Sense::click());
        if app.settings.show_hidden {
            ui.painter().rect_filled(r, 6.0, pal.sel);
        } else if resp.hovered() {
            ui.painter().rect_filled(r, 6.0, pal.hover);
        }
        icons::glyph(ui.painter(), Glyph::Eye, icons::centered(r, 16.0), if app.settings.show_hidden { pal.accent } else { pal.dim });
        if resp.on_hover_text("Show hidden items (Ctrl+H)").clicked() {
            actions.push(Action::ToggleHidden);
        }

        // Preview pane and settings.
        let previewing = app.settings.preview;
        let (r, resp) = ui.allocate_exact_size(vec2(30.0, 28.0), Sense::click());
        if previewing {
            ui.painter().rect_filled(r, 6.0, pal.sel);
        } else if resp.hovered() {
            ui.painter().rect_filled(r, 6.0, pal.hover);
        }
        icons::glyph(ui.painter(), Glyph::Panel, icons::centered(r, 16.0), if previewing { pal.accent } else { pal.dim });
        if resp.on_hover_text("Preview pane (Alt+P)").clicked() {
            actions.push(Action::TogglePreview);
        }
        if icon_button(ui, pal, Glyph::Gear, true, "Settings (Ctrl+,)") {
            actions.push(Action::OpenSettings);
        }
    });
}

/// Breadcrumb trail for `path`: label and the folder each crumb leads to.
fn crumbs(path: &Path) -> Vec<(String, PathBuf)> {
    let mut out = Vec::new();
    if cfg!(windows) || path.as_os_str().is_empty() {
        out.push((platform::ROOT_LABEL.to_string(), PathBuf::new()));
    }
    let mut chain: Vec<&Path> = path.ancestors().filter(|a| !a.as_os_str().is_empty()).collect();
    chain.reverse();
    for a in chain {
        out.push((platform::display_name(a), a.to_path_buf()));
    }
    out
}

fn address_bar(app: &mut App, ui: &mut Ui, pal: &Pal, width: f32, actions: &mut Vec<Action>) {
    let (rect, bg) = ui.allocate_exact_size(vec2(width, 28.0), Sense::click());
    let editing = app.address_edit.is_some();
    let p = ui.painter().clone();
    p.rect_filled(rect, 6.0, pal.field);
    p.rect_stroke(rect, 6.0, Stroke::new(1.0, if editing { pal.accent } else { pal.border }), StrokeKind::Inside);

    if let Some(text) = &mut app.address_edit {
        let inner = rect.shrink2(vec2(9.0, 2.0));
        let edit = TextEdit::singleline(text)
            .id(address_id())
            .frame(false)
            .vertical_align(Align::Center)
            .desired_width(inner.width());
        let resp = put_edit(ui, inner, edit);
        let mut close = false;
        if app.address_focus {
            app.address_focus = false;
            resp.request_focus();
            let mut state = TextEdit::load_state(ui.ctx(), address_id()).unwrap_or_default();
            let end = text.chars().count();
            state.cursor.set_char_range(Some(CCursorRange::two(CCursor::new(0), CCursor::new(end))));
            TextEdit::store_state(ui.ctx(), address_id(), state);
        } else if resp.lost_focus() {
            if ui.input(|i| i.key_pressed(Key::Enter)) {
                actions.push(Action::NavigateTyped(text.clone()));
            }
            close = true;
        }
        if close {
            app.address_edit = None;
        }
        return;
    }

    // Breadcrumbs. If the trail is too long, the leading crumbs collapse.
    let font = FontId::proportional(13.5);
    let trail = crumbs(&app.tab().path);
    let galleys: Vec<Arc<Galley>> =
        trail.iter().map(|(label, _)| p.layout_no_wrap(label.clone(), font.clone(), pal.text)).collect();
    let pad = 7.0;
    let sep = 14.0;
    let widths: Vec<f32> = galleys.iter().map(|g| g.size().x + pad * 2.0).collect();
    let avail = rect.width() - 16.0;
    let mut start = 0;
    let total = |from: usize| widths[from..].iter().sum::<f32>() + sep * (widths.len() - from) as f32;
    while start + 1 < widths.len() && total(start) + if start > 0 { 22.0 } else { 0.0 } > avail {
        start += 1;
    }

    let mut x = rect.left() + 5.0;
    if start > 0 {
        p.text(pos2(x + 9.0, rect.center().y), Align2::CENTER_CENTER, "…", font.clone(), pal.dim);
        x += 22.0;
    }
    let last = trail.len() - 1;
    for i in start..trail.len() {
        let w = widths[i].min(rect.right() - 8.0 - x).max(0.0);
        let r = Rect::from_min_size(pos2(x, rect.top() + 3.0), vec2(w, rect.height() - 6.0));
        let resp = ui.interact(r, ui.id().with(("crumb", i)), Sense::click());
        if drop_zone(&mut app.drag, ui, r, &trail[i].1) {
            p.rect_filled(r, 5.0, pal.sel);
            p.rect_stroke(r, 5.0, Stroke::new(1.5, pal.accent), StrokeKind::Inside);
        } else if resp.hovered() {
            p.rect_filled(r, 5.0, pal.hover);
        }
        let color = if i == last { pal.text } else { pal.dim };
        text_in(&p.with_clip_rect(r), r.shrink2(vec2(pad, 0.0)), &trail[i].0, font.clone(), color, false);
        if resp.clicked() {
            actions.push(Action::Navigate(trail[i].1.clone()));
        }
        x += w;
        if i != last {
            icons::glyph(&p, Glyph::Chevron, icons::centered(Rect::from_min_size(pos2(x, rect.top()), vec2(sep, rect.height())), 12.0), pal.faint);
            x += sep;
        }
    }
    if bg.on_hover_cursor(CursorIcon::Text).clicked() {
        actions.push(Action::EditAddress);
    }
}

fn search_box(app: &mut App, ui: &mut Ui, pal: &Pal, width: f32, actions: &mut Vec<Action>) {
    let (rect, _) = ui.allocate_exact_size(vec2(width, 28.0), Sense::hover());
    let p = ui.painter().clone();
    let focused = ui.memory(|m| m.has_focus(search_id()));
    let take_focus = std::mem::take(&mut app.focus_search);
    let tab = &mut app.tabs[app.active];
    let lit = focused || tab.search.is_some();
    p.rect_filled(rect, 6.0, pal.field);
    p.rect_stroke(rect, 6.0, Stroke::new(1.0, if lit { pal.accent } else { pal.border }), StrokeKind::Inside);
    let icon_r = Rect::from_min_size(rect.min, vec2(30.0, rect.height()));
    icons::glyph(&p, Glyph::Search, icons::centered(icon_r, 14.0), if lit { pal.accent } else { pal.dim });

    let has_text = !tab.filter.is_empty();
    let inner = Rect::from_min_max(
        pos2(rect.left() + 29.0, rect.top() + 2.0),
        pos2(rect.right() - if has_text { 26.0 } else { 8.0 }, rect.bottom() - 2.0),
    );
    let hint = if tab.path.as_os_str().is_empty() { "Filter".to_string() } else { format!("Search {}", tab.title()) };
    let edit = TextEdit::singleline(&mut tab.filter)
        .id(search_id())
        .frame(false)
        .hint_text(hint)
        .vertical_align(Align::Center)
        .desired_width(inner.width());
    let resp = put_edit(ui, inner, edit);
    if take_focus {
        resp.request_focus();
    }
    if resp.changed() {
        actions.push(Action::FilterChanged);
    }
    // Ctrl+Enter does not end editing by itself, so it is caught here.
    if resp.has_focus() && ui.input(|i| i.modifiers.command && i.key_pressed(Key::Enter)) {
        actions.push(Action::DeepSearch(true));
        resp.surrender_focus();
    } else if resp.lost_focus() {
        let (enter, escape, inside) = ui.input(|i| (i.key_pressed(Key::Enter), i.key_pressed(Key::Escape), i.modifiers.command));
        if enter {
            actions.push(Action::DeepSearch(inside));
        } else if escape {
            actions.push(Action::ClearSearch);
        }
    }
    if has_text {
        let x_r = Rect::from_center_size(pos2(rect.right() - 14.0, rect.center().y), vec2(18.0, 18.0));
        let x = ui.interact(x_r, ui.id().with("search-clear"), Sense::click());
        if x.hovered() {
            p.rect_filled(x_r, 5.0, pal.hover);
        }
        icons::glyph(&p, Glyph::Close, icons::centered(x_r, 11.0), pal.dim);
        if x.clicked() {
            actions.push(Action::ClearSearch);
        }
    }
}

// ---------------------------------------------------------------------------
// Sidebar
// ---------------------------------------------------------------------------

fn sidebar(app: &mut App, ui: &mut Ui, pal: &Pal, actions: &mut Vec<Action>) {
    let current = app.tab().path.clone();
    let in_search = app.tab().search.is_some();
    let drag = &mut app.drag;
    let pins = &app.settings.pinned;
    let as_places = |folders: &[PathBuf]| -> Vec<Place> {
        folders.iter().map(|p| Place { label: platform::display_name(p), path: p.clone(), icon: PlaceIcon::Folder }).collect()
    };
    let pinned = as_places(pins);
    let recent: Vec<PathBuf> = app.settings.recent.iter().filter(|p| !pins.contains(p) && **p != current).cloned().collect();
    let recent = as_places(&recent);
    ScrollArea::vertical().id_salt("sidebar-scroll").auto_shrink([false, false]).show(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 1.0;
        ui.add_space(8.0);
        let mut section = |ui: &mut Ui, title: Option<&str>, places: &[Place]| {
            if places.is_empty() {
                return;
            }
            if let Some(title) = title {
                ui.add_space(10.0);
                let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 20.0), Sense::hover());
                ui.painter().text(
                    pos2(r.left() + 16.0, r.center().y),
                    Align2::LEFT_CENTER,
                    title.to_uppercase(),
                    FontId::proportional(10.5),
                    pal.faint.lerp_to_gamma(pal.dim, 0.5),
                );
            }
            for place in places {
                let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 28.0), Sense::click());
                let r = Rect::from_min_max(pos2(r.left() + 6.0, r.top()), pos2(r.right() - 7.0, r.bottom()));
                let here = !in_search && place.path == current;
                let receiving = drop_zone(drag, ui, r, &place.path);
                let p = ui.painter();
                if receiving {
                    p.rect_filled(r, 6.0, pal.sel);
                    p.rect_stroke(r, 6.0, Stroke::new(1.5, pal.accent), StrokeKind::Inside);
                } else if here {
                    p.rect_filled(r, 6.0, pal.sel);
                } else if resp.hovered() {
                    p.rect_filled(r, 6.0, pal.hover);
                }
                let icon_r = Rect::from_min_size(pos2(r.left() + 8.0, r.top()), vec2(18.0, r.height()));
                icons::place(p, place.icon, icons::centered(icon_r, 16.0), if here { pal.text } else { pal.dim }, pal.accent);
                let text_r = Rect::from_min_max(pos2(r.left() + 34.0, r.top()), pos2(r.right() - 6.0, r.bottom()));
                text_in(p, text_r, &place.label, FontId::proportional(13.5), pal.text, false);
                if resp.clicked() {
                    actions.push(Action::Navigate(place.path.clone()));
                } else if resp.middle_clicked() {
                    actions.push(Action::NewTabAt(place.path.clone()));
                }
                if !place.path.as_os_str().is_empty() {
                    resp.context_menu(|ui| {
                        if ui.button("Open in new tab").clicked() {
                            actions.push(Action::NewTabAt(place.path.clone()));
                            ui.close();
                        }
                        let label = if pins.contains(&place.path) { "Unpin" } else { "Pin to sidebar" };
                        if ui.button(label).clicked() {
                            actions.push(Action::TogglePin(place.path.clone()));
                            ui.close();
                        }
                    });
                    resp.on_hover_text(place.path.to_string_lossy());
                }
            }
        };
        section(ui, None, &app.side.places);
        section(ui, Some("Pinned"), &pinned);
        section(ui, Some(if cfg!(windows) { "Drives" } else { "Devices" }), &app.side.drives);
        section(ui, Some(app.side.extra_title), &app.side.extra);
        section(ui, Some("Recent"), &recent);
        ui.add_space(8.0);
    });
}

// ---------------------------------------------------------------------------
// Status bar
// ---------------------------------------------------------------------------

fn status_bar(app: &mut App, ui: &mut Ui, pal: &Pal, actions: &mut Vec<Action>) {
    let rect = ui.max_rect();
    let p = ui.painter().clone();
    let font = FontId::proportional(12.0);
    let tab = app.tab();
    let shown = tab.view.len() as u64;

    let mut left = if let Some(q) = &tab.search {
        let mut s = format!("{} {}{} “{q}”", fsx::fmt_count(shown), if tab.search_inside { "file" } else { "result" }, match (tab.search_inside, shown == 1) { (true, true) => " containing", (true, false) => "s containing", (false, true) => " for", (false, false) => "s for" });
        if tab.loading {
            s.push_str("  ·  searching…");
        } else if tab.truncated {
            s.push_str("  ·  stopped at the result limit");
        }
        s
    } else if !tab.filter.is_empty() {
        format!("{} of {} items  ·  Enter searches subfolders by name, Ctrl+Enter inside files", fsx::fmt_count(shown), fsx::fmt_count(tab.entries.len() as u64))
    } else {
        let mut s = format!("{} item{}", fsx::fmt_count(shown), if shown == 1 { "" } else { "s" });
        let hidden = tab.entries.len() as u64 - shown.min(tab.entries.len() as u64);
        if hidden > 0 && !tab.loading {
            s.push_str(&format!("  ({} hidden)", fsx::fmt_count(hidden)));
        }
        s
    };
    if tab.sel_count > 0 {
        left.push_str(&format!("  ·  {} selected", fsx::fmt_count(tab.sel_count as u64)));
        if tab.sel_size > 0 {
            left.push_str(&format!("  ·  {}", fsx::fmt_size(tab.sel_size)));
        }
    }

    // Right side: a running operation, else a message, else how fast the folder loaded.
    let mut right_edge = rect.right() - 12.0;
    if let Some(op) = app.ops.first().map(|job| &job.run) {
        let cancel_r = Rect::from_min_max(pos2(right_edge - 56.0, rect.top() + 3.0), pos2(right_edge, rect.bottom() - 3.0));
        let cancel = ui.interact(cancel_r, ui.id().with("op-cancel"), Sense::click());
        p.rect_filled(cancel_r, 5.0, if cancel.hovered() { pal.sel } else { pal.hover });
        p.text(cancel_r.center(), Align2::CENTER_CENTER, "Cancel", font.clone(), pal.text);
        if cancel.clicked() {
            actions.push(Action::CancelOp(0));
        }
        right_edge = cancel_r.left() - 10.0;

        let done = op.progress.done_bytes.load(Ordering::Relaxed);
        let total = op.progress.total_bytes.load(Ordering::Relaxed);
        let items = op.progress.done_items.load(Ordering::Relaxed);
        let mut label = format!("{}…", op.title);
        if total > 0 {
            let frac = (done as f32 / total as f32).clamp(0.0, 1.0);
            let bar = Rect::from_min_max(pos2(right_edge - 120.0, rect.center().y - 3.0), pos2(right_edge, rect.center().y + 3.0));
            p.rect_filled(bar, 3.0, pal.hover);
            p.rect_filled(Rect::from_min_max(bar.min, pos2(bar.left() + bar.width() * frac, bar.bottom())), 3.0, pal.accent);
            right_edge = bar.left() - 10.0;
            label = format!("{}  {} of {}", label, fsx::fmt_size(done), fsx::fmt_size(total));
        } else if items > 0 {
            label = format!("{label}  {} done", fsx::fmt_count(items));
        }
        if app.ops.len() > 1 {
            label = format!("{label}  (+{} queued)", app.ops.len() - 1);
        }
        let r = Rect::from_min_max(pos2(rect.center().x, rect.top()), pos2(right_edge, rect.bottom()));
        right_edge -= text_in(&p, r, &label, font.clone(), pal.text, true) + 16.0;
    } else if let Some(t) = &app.toast {
        let r = Rect::from_min_max(pos2(rect.center().x, rect.top()), pos2(right_edge, rect.bottom()));
        right_edge -= text_in(&p, r, &t.text, font.clone(), if t.error { pal.error } else { pal.text }, true) + 16.0;
    } else if let (Some(d), false) = (tab.load_time, tab.loading) {
        let label = format!("{} in {}", if tab.search.is_some() { "searched" } else { "listed" }, fsx::fmt_duration(d));
        let r = Rect::from_min_max(pos2(rect.center().x, rect.top()), pos2(right_edge, rect.bottom()));
        right_edge -= text_in(&p, r, &label, font.clone(), pal.faint.lerp_to_gamma(pal.dim, 0.6), true) + 16.0;
    }

    let r = Rect::from_min_max(pos2(rect.left() + 14.0, rect.top()), pos2(right_edge.max(rect.left() + 14.0), rect.bottom()));
    text_in(&p, r, &left, font, pal.dim, false);
}

// ---------------------------------------------------------------------------
// File list
// ---------------------------------------------------------------------------

/// Horizontal layout of the details columns. Narrow windows drop columns
/// from the left (date first) so the name always keeps a usable width.
struct Cols {
    left: f32,
    name_r: f32,
    date: Option<(f32, f32)>,
    kind: Option<(f32, f32)>,
    size: Option<(f32, f32)>,
}

impl Cols {
    fn new(header: Rect, w: &[f32; 3]) -> Self {
        let left = header.left();
        let right = header.right() - SCROLL_W;
        let room = right - left - 200.0;
        let size = (room >= w[2]).then(|| (right - w[2], right));
        let kind = (room >= w[2] + w[1]).then(|| (right - w[2] - w[1], right - w[2]));
        let date = (room >= w[2] + w[1] + w[0]).then(|| (right - w[2] - w[1] - w[0], right - w[2] - w[1]));
        let name_r = date.or(kind).or(size).map_or(right, |c| c.0);
        Cols { left, name_r, date, kind, size }
    }
}

fn header(ui: &mut Ui, pal: &Pal, rect: Rect, cols: &Cols, tab: &Tab, col_w: &mut [f32; 3], actions: &mut Vec<Action>) {
    let p = ui.painter().clone();
    p.hline(rect.x_range(), rect.bottom() - 0.5, Stroke::new(1.0, pal.border));
    let font = FontId::proportional(12.0);
    let cells = [
        (SortKey::Name, "Name", Some((cols.left, cols.name_r)), false),
        (SortKey::Modified, "Date modified", cols.date, false),
        (SortKey::Type, "Type", cols.kind, false),
        (SortKey::Size, "Size", cols.size, true),
    ];
    for (i, (key, label, span, right_aligned)) in cells.into_iter().enumerate() {
        let Some((l, r)) = span else { continue };
        let cell = Rect::from_min_max(pos2(l, rect.top()), pos2(r, rect.bottom() - 1.0));
        let resp = ui.interact(cell, ui.id().with(("header", i)), Sense::click());
        if resp.hovered() {
            p.rect_filled(cell.shrink2(vec2(2.0, 3.0)), 5.0, pal.hover);
        }
        let sorted = tab.sort == key;
        let color = if sorted { pal.text } else { pal.dim };
        let pad_l = if i == 0 { 38.0 } else { 10.0 };
        let text_r = Rect::from_min_max(pos2(l + pad_l, cell.top()), pos2(r - if right_aligned { 12.0 } else { 22.0 }, cell.bottom()));
        let w = text_in(&p, text_r, label, font.clone(), color, right_aligned);
        if sorted {
            let ax = if right_aligned { text_r.right() - w - 16.0 } else { text_r.left() + w + 3.0 };
            let arrow = Rect::from_min_size(pos2(ax, cell.center().y - 6.0), vec2(12.0, 12.0));
            icons::glyph(&p, if tab.asc { Glyph::SortUp } else { Glyph::SortDown }, arrow, pal.dim);
        }
        if resp.clicked() {
            actions.push(Action::Sort(key));
        }
        // Drag the left edge of a fixed column to resize it.
        if i > 0 {
            p.vline(l, (rect.top() + 7.0)..=(rect.bottom() - 7.0), Stroke::new(1.0, pal.border));
            let grip = Rect::from_min_max(pos2(l - 4.0, rect.top()), pos2(l + 4.0, rect.bottom()));
            let drag = ui.interact(grip, ui.id().with(("grip", i)), Sense::drag()).on_hover_cursor(CursorIcon::ResizeHorizontal);
            if drag.dragged() {
                ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
                let dx = drag.drag_delta().x;
                let k = i - 1;
                let before = col_w[k];
                col_w[k] = (col_w[k] - dx).clamp(60.0, 420.0);
                if k > 0 {
                    // Keep the columns to the right where they are.
                    let applied = before - col_w[k];
                    col_w[k - 1] = (col_w[k - 1] + applied).clamp(60.0, 420.0);
                }
            }
        }
    }
}

/// Where each item sits in the scrolling area, for both views: a single
/// column of rows in the details view, a grid of tiles in the icon view.
struct Geom {
    n: usize,
    cols: usize,
    cell: Vec2,
    left: f32,
}

impl Geom {
    fn rows(&self) -> usize {
        self.n.div_ceil(self.cols)
    }

    fn height(&self) -> f32 {
        self.rows() as f32 * self.cell.y
    }

    /// Item under a point given in content coordinates.
    fn index_at(&self, p: Vec2) -> Option<usize> {
        if p.y < 0.0 || p.x < self.left {
            return None;
        }
        let col = ((p.x - self.left) / self.cell.x) as usize;
        if col >= self.cols {
            return None;
        }
        let i = (p.y / self.cell.y) as usize * self.cols + col;
        (i < self.n).then_some(i)
    }

    /// Cell of item `i`, in content coordinates.
    fn cell_rect(&self, i: usize) -> Rect {
        let (row, col) = (i / self.cols, i % self.cols);
        Rect::from_min_size(pos2(self.left + col as f32 * self.cell.x, row as f32 * self.cell.y), self.cell)
    }

    /// Rows and columns touched by the box between two content points:
    /// `(first_row, last_row, first_col, last_col)`.
    fn span(&self, a: Vec2, b: Vec2) -> Option<(usize, usize, usize, usize)> {
        let (x0, x1) = (a.x.min(b.x), a.x.max(b.x));
        let (y0, y1) = (a.y.min(b.y), a.y.max(b.y));
        if self.n == 0 || y1 < 0.0 || x1 < self.left {
            return None;
        }
        let r0 = (y0.max(0.0) / self.cell.y) as usize;
        let r1 = ((y1 / self.cell.y) as usize).min(self.rows() - 1);
        let c0 = ((x0 - self.left).max(0.0) / self.cell.x) as usize;
        let c1 = (((x1 - self.left) / self.cell.x) as usize).min(self.cols - 1);
        (r0 <= r1 && c0 <= c1).then_some((r0, r1, c0, c1))
    }
}

/// While files are being dragged, offers `rect` as a place to drop them into
/// `dest`. Returns true when the pointer is on it (the caller highlights it).
fn drop_zone(drag: &mut Option<DragState>, ui: &Ui, rect: Rect, dest: &Path) -> bool {
    let Some(drag) = drag else { return false };
    if !drag.accepts(dest) {
        return false;
    }
    let over = ui.ctx().pointer_latest_pos().is_some_and(|p| rect.contains(p));
    if over {
        drag.target = Some(dest.to_path_buf());
    }
    over
}

/// Up to two centred lines of text for a tile label.
fn tile_label(p: &Painter, text: &str, font: FontId, color: Color32, width: f32) -> Arc<Galley> {
    let mut job = LayoutJob::simple(text.to_owned(), font, color, width.max(8.0));
    job.wrap.max_rows = 2;
    job.wrap.break_anywhere = false;
    job.halign = Align::Center;
    p.layout_job(job)
}

/// The in-place rename text field.
fn rename_field(ui: &mut Ui, pal: &Pal, field: Rect, rn: &mut Rename, is_dir: bool, centered: bool, actions: &mut Vec<Action>) {
    let p = ui.painter().clone();
    p.rect_filled(field, 4.0, pal.field);
    p.rect_stroke(field, 4.0, Stroke::new(1.0, pal.accent), StrokeKind::Inside);
    let inner = field.shrink2(vec2(5.0, 0.0));
    let edit = TextEdit::singleline(&mut rn.text)
        .id(rename_id())
        .frame(false)
        .font(FontId::proportional(13.5))
        .horizontal_align(if centered { Align::Center } else { Align::LEFT })
        .vertical_align(Align::Center)
        .desired_width(inner.width());
    let r = put_edit(ui, inner, edit);
    if rn.just_started {
        rn.just_started = false;
        r.request_focus();
        // Preselect the name without its extension.
        let stem = match rn.text.rfind('.') {
            Some(i) if i > 0 && !is_dir => rn.text[..i].chars().count(),
            _ => rn.text.chars().count(),
        };
        let mut state = TextEdit::load_state(ui.ctx(), rename_id()).unwrap_or_default();
        state.cursor.set_char_range(Some(CCursorRange::two(CCursor::new(0), CCursor::new(stem))));
        TextEdit::store_state(ui.ctx(), rename_id(), state);
    } else if r.lost_focus() {
        if ui.input(|i| i.key_pressed(Key::Escape)) {
            actions.push(Action::CancelRename);
        } else {
            actions.push(Action::CommitRename(rn.text.clone()));
        }
    }
}

fn file_list(app: &mut App, ui: &mut Ui, pal: &Pal, actions: &mut Vec<Action>) {
    let ctx = ui.ctx().clone();
    ui.spacing_mut().item_spacing = Vec2::ZERO;
    let typing = text_focused(&ctx);
    let menu = MenuInfo {
        can_paste: app.can_paste(),
        show_hidden: app.settings.show_hidden,
        undo: app.undo_label(),
        redo: app.redo_label(),
        icons: app.settings.view == ViewMode::Icons,
        pinned: app.settings.pinned.clone(),
    };
    let icons_mode = menu.icons;
    let icon = app.settings.icon_size;
    let row_h = app.settings.density.row_height();
    // Real file-type icons come from the system; elsewhere the drawn ones are used.
    let system_icons = cfg!(windows) && app.settings.system_icons;
    let whole = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));

    let (header_rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), HEADER_H), Sense::hover());
    let cols = Cols::new(header_rect, &app.settings.col_w);
    header(ui, pal, header_rect, &cols, &app.tabs[app.active], &mut app.settings.col_w, actions);

    let body = ui.available_rect_before_wrap();
    let n = app.tabs[app.active].view.len();
    let geom = if icons_mode {
        let usable = body.width() - SCROLL_W - 8.0;
        let count = (usable / (icon + 30.0)).floor().max(1.0) as usize;
        Geom { n, cols: count, cell: vec2(usable / count as f32, icon + 50.0), left: 4.0 }
    } else {
        Geom { n, cols: 1, cell: vec2(body.width(), row_h), left: 0.0 }
    };
    app.grid_cols = geom.cols;
    app.page_rows = ((body.height() / geom.cell.y) as usize).max(1);

    let tab = &mut app.tabs[app.active];
    let band = &mut app.band;
    let drag = &mut app.drag;
    let thumbs = &mut app.thumbs;
    let cut = &app.cut;
    let draggable = !tab.path.as_os_str().is_empty();

    // Thin activity line while a load takes long enough to notice.
    if tab.loading && tab.load_started.elapsed().as_millis() > 120 {
        let t = ui.input(|i| i.time) as f32;
        let w = body.width() * 0.25;
        let x = body.left() + (body.width() + w) * (t * 0.9).fract() - w;
        let bar = Rect::from_min_max(pos2(x.max(body.left()), body.top()), pos2((x + w).min(body.right()), body.top() + 2.0));
        ui.painter().rect_filled(bar, 1.0, pal.accent);
        ctx.request_repaint();
    }

    let content_h = geom.height();
    let viewport_h = body.height();

    // One-shot scroll requests (restoring a position, keeping the cursor visible).
    let mut want: Option<f32> = None;
    if let Some(s) = tab.set_scroll {
        if s <= 0.0 || !tab.loading || content_h >= s + viewport_h {
            want = Some(s);
            tab.set_scroll = None;
        }
    }
    if let Some(item) = tab.reveal_row.take() {
        let cur = want.unwrap_or(tab.scroll_offset);
        let row = (item / geom.cols) as f32;
        let (top, bottom) = (row * geom.cell.y, (row + 1.0) * geom.cell.y);
        if top < cur {
            want = Some(top);
        } else if bottom > cur + viewport_h {
            want = Some(bottom - viewport_h);
        }
    }

    let mut area = ScrollArea::vertical()
        .id_salt(("files", tab.id))
        .auto_shrink([false, false])
        .scroll_source(egui::scroll_area::ScrollSource { drag: false, ..egui::scroll_area::ScrollSource::ALL });
    if let Some(offset) = want {
        area = area.vertical_scroll_offset(offset.max(0.0));
    }

    let out = area.show_viewport(ui, |ui, viewport| {
        let origin = ui.max_rect().min;
        let width = ui.available_width();
        let content = Rect::from_min_size(origin, vec2(width, content_h.max(viewport.height())));
        let resp = ui.allocate_rect(content, Sense::click_and_drag());
        let p = ui.painter().clone();
        let clip = ui.clip_rect();
        let mods = ui.input(|i| i.modifiers);
        let font = FontId::proportional(13.5);
        let small = FontId::proportional(12.5);
        let name_l = cols.left + 38.0;
        let item_at = |pos: Pos2| geom.index_at(pos - origin);
        let on_screen = |i: usize| geom.cell_rect(i).translate(origin.to_vec2());

        // ---- mouse ----
        if resp.clicked() {
            match resp.interact_pointer_pos().and_then(item_at) {
                Some(i) if mods.shift => tab.select_range_to(i, mods.command),
                Some(i) if mods.command => tab.toggle(i),
                Some(i) => tab.select_only(i),
                None => tab.clear_selection(),
            }
        }
        if resp.double_clicked() {
            if let Some(i) = resp.interact_pointer_pos().and_then(item_at) {
                actions.push(Action::OpenRow(i));
            }
        }
        if resp.middle_clicked() {
            if let Some(i) = resp.interact_pointer_pos().and_then(item_at) {
                if tab.entry(i).is_dir() {
                    actions.push(Action::NewTabAt(tab.entry_path(i)));
                }
            }
        }
        if resp.secondary_clicked() {
            match resp.interact_pointer_pos().and_then(item_at) {
                Some(i) => {
                    if !tab.entry(i).selected {
                        tab.select_only(i);
                    }
                }
                None => tab.clear_selection(),
            }
        }

        // A drag that starts on an item's icon or name picks the item up;
        // one that starts on empty space draws a selection box.
        if resp.drag_started_by(PointerButton::Primary) {
            if let Some(start) = ui.input(|i| i.pointer.press_origin()) {
                let grabbed = item_at(start).filter(|&i| {
                    if !draggable {
                        false
                    } else if icons_mode {
                        on_screen(i).shrink(6.0).contains(start)
                    } else {
                        let text_w = elided(&p, tab.entry(i).fname(), font.clone(), pal.text, cols.name_r - 10.0 - name_l).size().x;
                        start.x >= cols.left + 6.0 && start.x <= name_l + text_w + 8.0
                    }
                });
                match grabbed {
                    Some(i) => {
                        if !tab.entry(i).selected {
                            tab.select_only(i);
                        }
                        *drag = Some(DragState { paths: tab.selected_paths(), target: None });
                    }
                    None => *band = Some(Band { start: start - origin, additive: mods.command }),
                }
            }
        }

        let mut band_rect = None;
        if let Some(b) = band.as_ref() {
            match ui.input(|i| i.pointer.latest_pos()) {
                Some(cur) if resp.dragged_by(PointerButton::Primary) => {
                    let end = cur - origin;
                    match geom.span(b.start, end) {
                        Some((r0, r1, _, _)) if geom.cols == 1 => tab.select_span(r0, r1, b.additive),
                        Some((r0, r1, c0, c1)) => {
                            let cells = (r0..=r1).flat_map(|r| (c0..=c1).map(move |c| r * geom.cols + c));
                            tab.select_indices(cells, b.additive);
                        }
                        None if !b.additive => tab.clear_selection(),
                        None => {}
                    }
                    if let Some(at) = geom.index_at(end) {
                        tab.focus = Some(at);
                    }
                    band_rect = Some(Rect::from_two_pos(origin + b.start, cur));
                    if cur.y < clip.top() + 18.0 {
                        ui.scroll_with_delta(vec2(0.0, 16.0));
                        ctx.request_repaint();
                    } else if cur.y > clip.bottom() - 18.0 {
                        ui.scroll_with_delta(vec2(0.0, -16.0));
                        ctx.request_repaint();
                    }
                }
                _ => *band = None,
            }
        }

        // While dragging files, a folder under the pointer can take them.
        let mut drop_item = None;
        if drag.is_some() {
            if let Some(pos) = ctx.pointer_latest_pos().filter(|p| clip.contains(*p)) {
                if let Some(i) = item_at(pos) {
                    let e = tab.entry(i);
                    if e.is_dir() && !e.selected && drop_zone(drag, ui, on_screen(i), &tab.entry_path(i)) {
                        drop_item = Some(i);
                    }
                }
                // Keep scrolling reachable during a drag.
                if pos.y < clip.top() + 18.0 {
                    ui.scroll_with_delta(vec2(0.0, 14.0));
                    ctx.request_repaint();
                } else if pos.y > clip.bottom() - 18.0 {
                    ui.scroll_with_delta(vec2(0.0, -14.0));
                    ctx.request_repaint();
                }
            }
        }

        resp.context_menu(|ui| context_menu(ui, tab, &menu, actions));

        // ---- visible items ----
        let first = (viewport.min.y / geom.cell.y).floor().max(0.0) as usize * geom.cols;
        let last = ((viewport.max.y / geom.cell.y).ceil().max(0.0) as usize * geom.cols).min(n);
        let hover = if band.is_none() && drag.is_none() { resp.hover_pos().and_then(item_at) } else { None };
        let rename_row = tab.rename_row();
        let dim = pal.faint.lerp_to_gamma(pal.dim, 0.5);

        for vi in first..last {
            let e = &tab.entries[tab.view[vi] as usize];
            let cell = on_screen(vi);
            let tile = if icons_mode {
                cell.shrink2(vec2(3.0, 2.0))
            } else {
                Rect::from_min_max(pos2(origin.x + 5.0, cell.top() + 0.5), pos2(origin.x + width - 3.0, cell.bottom() - 0.5))
            };
            if e.selected || drop_item == Some(vi) {
                p.rect_filled(tile, 5.0, pal.sel);
            } else if hover == Some(vi) {
                p.rect_filled(tile, 5.0, pal.hover);
            }
            if drop_item == Some(vi) {
                p.rect_stroke(tile, 5.0, Stroke::new(1.5, pal.accent), StrokeKind::Inside);
            } else if tab.focus == Some(vi) && !typing && tab.sel_count != 1 {
                p.rect_stroke(tile, 5.0, Stroke::new(1.0, pal.accent.gamma_multiply(0.8)), StrokeKind::Inside);
            }

            let faded = e.is_hidden() || (!cut.is_empty() && cut.contains(&fsx::entry_path(&tab.path, e)));
            let name_color = if faded { pal.dim } else { pal.text };
            let kind = fsx::kind_of(e);

            if icons_mode {
                // Picture or icon on top, name underneath.
                let art = Rect::from_min_size(pos2((cell.center().x - icon / 2.0).round(), cell.top() + 6.0), vec2(icon, icon));
                let mut pictured = false;
                if thumbs::wanted(kind, e.ext()) {
                    let path = fsx::entry_path(&tab.path, e);
                    if let Some(texture) = thumbs.get(&path, e.modified, e.size, &ctx) {
                        let size = texture.size_vec2();
                        let scale = (icon / size.x).min(icon / size.y).min(1.5);
                        let r = Rect::from_center_size(art.center(), size * scale);
                        let tint = if faded { Color32::WHITE.gamma_multiply(0.5) } else { Color32::WHITE };
                        p.image(texture.id(), r, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), tint);
                        p.rect_stroke(r, 0.0, Stroke::new(1.0, pal.border), StrokeKind::Outside);
                        if kind == fsx::Kind::Video {
                            // A small play badge tells a video frame from a picture.
                            let c = r.right_bottom() - vec2(15.0, 15.0);
                            p.circle_filled(c, 10.0, Color32::from_black_alpha(170));
                            let play = vec![c + vec2(-3.5, -5.0), c + vec2(5.5, 0.0), c + vec2(-3.5, 5.0)];
                            p.add(egui::Shape::convex_polygon(play, Color32::WHITE, Stroke::NONE));
                        }
                        pictured = true;
                    }
                }
                if !pictured {
                    let own = if system_icons && !e.is_dir() { thumbs.icon(e.ext(), true, || fsx::entry_path(&tab.path, e), &ctx).map(|t| t.id()) } else { None };
                    match own {
                        Some(id) => {
                            let tint = if faded { Color32::WHITE.gamma_multiply(0.5) } else { Color32::WHITE };
                            p.image(id, icons::centered(art, (icon * 0.62).round().min(128.0)), whole, tint);
                        }
                        None => icons::file(&p, kind, icons::centered(art, (icon * 0.72).round()), pal.dark, faded),
                    }
                }
                let text_top = art.bottom() + 5.0;
                match tab.rename.as_mut() {
                    Some(rn) if rename_row == Some(vi) => {
                        let field = Rect::from_min_max(pos2(cell.left() + 4.0, text_top - 2.0), pos2(cell.right() - 4.0, text_top + 22.0));
                        rename_field(ui, pal, field, rn, e.is_dir(), true, actions);
                    }
                    _ => {
                        let label = tile_label(&p, e.fname(), small.clone(), name_color, cell.width() - 12.0);
                        p.galley(pos2(cell.center().x, text_top), label, name_color);
                    }
                }
                continue;
            }

            // Details row.
            let y = cell.top();
            let line = |l: f32, r: f32| Rect::from_min_max(pos2(l, y), pos2(r, y + row_h));
            let icon_r = Rect::from_min_size(pos2(cols.left + 12.0, y), vec2(18.0, row_h));
            let own = if system_icons && !e.is_dir() { thumbs.icon(e.ext(), false, || fsx::entry_path(&tab.path, e), &ctx).map(|t| t.id()) } else { None };
            match own {
                Some(id) => {
                    let tint = if faded { Color32::WHITE.gamma_multiply(0.5) } else { Color32::WHITE };
                    p.image(id, icons::centered(icon_r, 16.0), whole, tint);
                }
                None => icons::file(&p, kind, icons::centered(icon_r, 16.0), pal.dark, faded),
            }
            match tab.rename.as_mut() {
                Some(rn) if rename_row == Some(vi) => {
                    let field = Rect::from_min_max(pos2(name_l - 5.0, y + 2.0), pos2(cols.name_r - 8.0, y + row_h - 2.0));
                    rename_field(ui, pal, field, rn, e.is_dir(), false, actions);
                }
                _ => {
                    let used = text_in(&p, line(name_l, cols.name_r - 10.0), e.fname(), font.clone(), name_color, false);
                    // Search results also say where the item lives.
                    let parent = e.parent_rel();
                    let rest = line(name_l + used + 12.0, cols.name_r - 10.0);
                    if !parent.is_empty() && rest.width() > 40.0 {
                        text_in(&p, rest, parent, small.clone(), dim, false);
                    }
                }
            }
            if let Some((l, r)) = cols.date {
                text_in(&p, line(l + 10.0, r - 8.0), &fsx::fmt_time(e.modified), small.clone(), pal.dim, false);
            }
            if let Some((l, r)) = cols.kind {
                text_in(&p, line(l + 10.0, r - 8.0), &fsx::type_name(e), small.clone(), pal.dim, false);
            }
            if let Some((l, r)) = cols.size {
                if !e.is_dir() || e.flags & fsx::F_DRIVE != 0 {
                    text_in(&p, line(l + 6.0, r - 12.0), &fsx::fmt_size(e.size), small.clone(), pal.dim, true);
                }
            }
        }

        if let Some(r) = band_rect {
            let r = r.intersect(clip.expand(2.0));
            p.rect_filled(r, 2.0, pal.accent.gamma_multiply(0.16));
            p.rect_stroke(r, 2.0, Stroke::new(1.0, pal.accent.gamma_multiply(0.9)), StrokeKind::Inside);
        }
    });
    tab.scroll_offset = out.state.offset.y;

    // Empty states.
    if n == 0 {
        let p = ui.painter();
        let c = pos2(body.center().x, body.top() + (body.height() * 0.38).min(160.0));
        if let Some(err) = &tab.error {
            p.text(c, Align2::CENTER_CENTER, "Can't show this folder", FontId::proportional(16.0), pal.text);
            p.text(c + vec2(0.0, 26.0), Align2::CENTER_CENTER, err, FontId::proportional(13.0), pal.dim);
        } else if !tab.loading {
            let msg = if tab.search.is_some() {
                "No matches found"
            } else if !tab.filter.is_empty() {
                "Nothing here matches. Enter searches subfolders, Ctrl+Enter searches inside files"
            } else {
                "This folder is empty"
            };
            p.text(c, Align2::CENTER_CENTER, msg, FontId::proportional(14.0), pal.dim);
        } else if tab.load_started.elapsed().as_millis() > 250 {
            let msg = if tab.search.is_some() { "Searching…" } else { "Loading…" };
            p.text(c, Align2::CENTER_CENTER, msg, FontId::proportional(14.0), pal.dim);
        }
    }
}

/// Finishes or continues a drag of files: drop on release, hand over to the
/// operating system once the pointer leaves the window, and draw the label
/// that follows the pointer.
fn drag_feedback(app: &mut App, ctx: &Context, pal: &Pal, actions: &mut Vec<Action>) {
    let Some(drag) = &app.drag else { return };
    let (down, pos, copy, escape) =
        ctx.input(|i| (i.pointer.primary_down(), i.pointer.latest_pos(), i.modifiers.command, i.key_pressed(Key::Escape)));
    if escape {
        app.drag = None;
        return;
    }
    if !down {
        if let Some(dest) = drag.target.clone() {
            actions.push(Action::DropInto { sources: drag.paths.clone(), dest, copy });
        }
        app.drag = None;
        return;
    }
    let Some(pos) = pos.filter(|p| ctx.content_rect().contains(*p)) else {
        // Outside the window: from here on it is a drag between applications.
        if platform::can_drag_out() && !app.selftest {
            actions.push(Action::DragOut(drag.paths.clone()));
            app.drag = None;
        }
        return;
    };

    let n = drag.paths.len();
    let what = if n == 1 { platform::display_name(&drag.paths[0]) } else { format!("{n} items") };
    let label = match &drag.target {
        Some(dest) => format!("{} {what} to {}", if copy { "Copy" } else { "Move" }, platform::display_name(dest)),
        None => what,
    };
    ctx.set_cursor_icon(match (&drag.target, copy) {
        (Some(_), true) => CursorIcon::Copy,
        (Some(_), false) => CursorIcon::Move,
        (None, _) => CursorIcon::Grabbing,
    });
    let p = ctx.layer_painter(egui::LayerId::new(egui::Order::Tooltip, egui::Id::new("blitz-drag")));
    let galley = p.layout_no_wrap(label, FontId::proportional(12.5), pal.text);
    let pill = Rect::from_min_size(pos + vec2(14.0, 16.0), galley.size() + vec2(18.0, 10.0));
    p.rect_filled(pill, 6.0, pal.panel);
    p.rect_stroke(pill, 6.0, Stroke::new(1.0, if drag.target.is_some() { pal.accent } else { pal.border }), StrokeKind::Inside);
    p.galley(pill.min + vec2(9.0, 5.0), galley, pal.text);
    ctx.request_repaint();
}

/// What the context menu needs to know besides the tab.
struct MenuInfo {
    can_paste: bool,
    show_hidden: bool,
    undo: Option<String>,
    redo: Option<String>,
    icons: bool,
    pinned: Vec<PathBuf>,
}

fn context_menu(ui: &mut Ui, tab: &Tab, info: &MenuInfo, actions: &mut Vec<Action>) {
    ui.set_min_width(230.0);
    let mut item = |ui: &mut Ui, label: &str, shortcut: &str, enabled: bool, action: Action| {
        if ui.add_enabled(enabled, Button::new(label).shortcut_text(shortcut)).clicked() {
            actions.push(action);
            ui.close();
        }
    };
    let in_folder = !tab.path.as_os_str().is_empty();
    let searching = tab.search.is_some();

    if tab.sel_count > 0 {
        let single = tab.single_selected();
        item(ui, "Open", "Enter", true, Action::OpenSelection);
        if let Some(vi) = single.filter(|&vi| cfg!(windows) && !tab.entry(vi).is_dir()) {
            item(ui, "Open with…", "", true, Action::OpenWith(tab.entry_path(vi)));
        }
        if let Some(vi) = single {
            if tab.entry(vi).is_dir() {
                item(ui, "Open in new tab", "Middle-click", true, Action::NewTabAt(tab.entry_path(vi)));
                let folder = tab.entry_path(vi);
                let label = if info.pinned.contains(&folder) { "Unpin from sidebar" } else { "Pin to sidebar" };
                item(ui, label, "", true, Action::TogglePin(folder));
            }
            if searching {
                item(ui, "Open containing folder", "", true, Action::OpenLocation);
            }
        }
        ui.separator();
        item(ui, "Cut", "Ctrl+X", in_folder, Action::Cut);
        item(ui, "Copy", "Ctrl+C", in_folder, Action::Copy);
        item(ui, "Copy path", "Ctrl+Shift+C", true, Action::CopyPath);
        ui.separator();
        let any_archive = tab.view.iter().map(|&i| &tab.entries[i as usize]).any(|e| e.selected && !e.is_dir() && crate::archive::format_of(e.fname()).is_some());
        if any_archive {
            item(ui, "Extract here", "", in_folder, Action::Extract);
        }
        item(ui, "Compress to zip", "", in_folder && !searching, Action::Compress);
        ui.separator();
        item(ui, if tab.sel_count > 1 { "Rename all…" } else { "Rename" }, "F2", in_folder, Action::Rename);
        item(ui, "Delete", "Del", in_folder, Action::Delete { permanent: false });
        item(ui, "Delete permanently", "Shift+Del", in_folder, Action::Delete { permanent: true });
        ui.separator();
        item(ui, "Properties", "Alt+Enter", true, Action::Properties);
    } else {
        let here = in_folder && !searching;
        let undo = match &info.undo {
            Some(what) => format!("Undo {what}"),
            None => "Undo".to_string(),
        };
        item(ui, &undo, "Ctrl+Z", info.undo.is_some(), Action::Undo);
        if let Some(what) = &info.redo {
            item(ui, &format!("Redo {what}"), "Ctrl+Y", true, Action::Redo);
        }
        ui.separator();
        item(ui, "New folder", "Ctrl+Shift+N", here, Action::NewFolder);
        item(ui, "New file", "", here, Action::NewFile);
        ui.separator();
        item(ui, "Paste", "Ctrl+V", here && info.can_paste, Action::Paste);
        item(ui, "Select all", "Ctrl+A", !tab.view.is_empty(), Action::SelectAll);
        ui.separator();
        if info.icons {
            item(ui, "View as details", "Ctrl+1", true, Action::SetView(ViewMode::Details));
        } else {
            item(ui, "View as icons", "Ctrl+2", true, Action::SetView(ViewMode::Icons));
        }
        item(ui, if info.show_hidden { "Hide hidden items" } else { "Show hidden items" }, "Ctrl+H", true, Action::ToggleHidden);
        item(ui, "Refresh", "F5", true, Action::Refresh);
        ui.separator();
        item(ui, "Open terminal here", "", in_folder, Action::Terminal);
        item(ui, "Copy folder path", "", in_folder, Action::CopyPath);
        item(ui, "Properties", "Alt+Enter", in_folder, Action::Properties);
        ui.separator();
        let label = if info.pinned.contains(&tab.path) { "Unpin this folder" } else { "Pin this folder to the sidebar" };
        item(ui, label, "", in_folder, Action::TogglePin(tab.path.clone()));
        item(ui, "Settings…", "Ctrl+,", true, Action::OpenSettings);
    }
}

// ---------------------------------------------------------------------------
// Dialogs
// ---------------------------------------------------------------------------

fn dialogs(app: &mut App, ctx: &Context, pal: &Pal, actions: &mut Vec<Action>) {
    let Some(dialog) = &mut app.dialog else { return };
    let enter = ctx.input(|i| i.key_pressed(Key::Enter));
    let frame = Frame::popup(&ctx.style()).inner_margin(Margin::same(20));
    let modal = Modal::new(egui::Id::new("blitz-dialog")).frame(frame).show(ctx, |ui| {
        ui.set_width(420.0);
        ui.spacing_mut().item_spacing.y = 8.0;
        match dialog {
            Dialog::Settings => {
                let parts = SettingsParts { settings: &mut app.settings, start_folder: &mut app.start_folder_text, file: app.settings_path.as_deref() };
                settings_screen(parts, ui, ctx, pal, actions, enter);
            }
            Dialog::ConfirmDelete { paths, permanent } => {
                let what = if paths.len() == 1 {
                    format!("“{}”", platform::display_name(&paths[0]))
                } else {
                    format!("{} items", fsx::fmt_count(paths.len() as u64))
                };
                if *permanent {
                    ui.heading("Delete permanently?");
                    ui.label(format!("{what} will be deleted for good."));
                    let minutes = app.settings.hold_minutes;
                    ui.colored_label(pal.dim, if minutes > 0 {
                        format!("This skips the recycle bin. Ctrl+Z can bring it back for {minutes} min, while Blitz stays open and only for files on your main drive.")
                    } else {
                        "This skips the recycle bin and cannot be undone.".to_string()
                    });
                } else {
                    ui.heading("Move to the recycle bin?");
                    ui.label(format!("{what} will go to the recycle bin."));
                }
                button_row(ui, |ui| {
                    let delete = Button::new(egui::RichText::new("Delete").color(Color32::WHITE)).fill(pal.error);
                    if ui.add(delete).clicked() || enter {
                        actions.push(Action::ConfirmedDelete { paths: paths.clone(), permanent: *permanent });
                    }
                    if ui.button("Cancel").clicked() {
                        actions.push(Action::CloseDialog);
                    }
                });
            }
            Dialog::Properties(props) => {
                ui.heading(&props.title);
                ui.add_space(2.0);
                let bytes = props.job.bytes.load(Ordering::Relaxed);
                let files = props.job.files.load(Ordering::Relaxed);
                let dirs = props.job.dirs.load(Ordering::Relaxed);
                let done = props.job.done.load(Ordering::Relaxed);
                egui::Grid::new("props").num_columns(2).spacing(vec2(18.0, 7.0)).show(ui, |ui| {
                    for (k, v) in &props.rows {
                        ui.colored_label(pal.dim, *k);
                        ui.add(egui::Label::new(v).wrap());
                        ui.end_row();
                    }
                    ui.colored_label(pal.dim, "Size");
                    let mut size = format!("{}  ({} bytes)", fsx::fmt_size(bytes), fsx::fmt_count(bytes));
                    if !done {
                        size.push_str("  …");
                    }
                    ui.label(size);
                    ui.end_row();
                    if props.has_dirs {
                        ui.colored_label(pal.dim, "Contains");
                        ui.label(format!("{} files, {} folders", fsx::fmt_count(files), fsx::fmt_count(dirs)));
                        ui.end_row();
                    }
                });
                if !done {
                    ctx.request_repaint_after(std::time::Duration::from_millis(60));
                }
                button_row(ui, |ui| {
                    if ui.button("Close").clicked() || enter {
                        actions.push(Action::CloseDialog);
                    }
                });
            }
            Dialog::Errors { title, lines } => {
                ui.heading(title);
                ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
                    for line in lines {
                        ui.add(egui::Label::new(egui::RichText::new(line.as_str()).color(pal.dim)).wrap());
                    }
                });
                button_row(ui, |ui| {
                    if ui.button("Close").clicked() || enter {
                        actions.push(Action::CloseDialog);
                    }
                });
            }
            Dialog::BulkRename { names, pattern, find, replace, focus, .. } => {
                ui.set_width(520.0);
                ui.heading(format!("Rename {} items", fsx::fmt_count(names.len() as u64)));
                egui::Grid::new("bulk-rename").num_columns(2).spacing(vec2(16.0, 8.0)).show(ui, |ui| {
                    ui.label("New name");
                    let field = ui.add(TextEdit::singleline(pattern).id(bulk_id(0)).desired_width(360.0));
                    if std::mem::take(focus) {
                        field.request_focus();
                    }
                    ui.end_row();
                    ui.label("Find");
                    ui.add(TextEdit::singleline(find).id(bulk_id(1)).desired_width(360.0).hint_text("optional"));
                    ui.end_row();
                    ui.label("Replace with");
                    ui.add(TextEdit::singleline(replace).id(bulk_id(2)).desired_width(360.0));
                    ui.end_row();
                });
                ui.colored_label(pal.dim, "{name} is the old name, {n} numbers the items, {n:3} gives 001, 002… The extension is kept.");

                let planned = crate::rename::plan(names, pattern, find, replace);
                let problem = crate::rename::problem(&planned);
                let changes = names.iter().zip(&planned).filter(|(old, new)| old != new).count();
                Frame::new().fill(pal.field).stroke(Stroke::new(1.0, pal.border)).corner_radius(6.0).inner_margin(Margin::same(8)).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    for (old, new) in names.iter().zip(&planned).take(6) {
                        ui.horizontal(|ui| {
                            ui.colored_label(pal.dim, old);
                            ui.colored_label(pal.faint, "→");
                            ui.label(new);
                        });
                    }
                    if names.len() > 6 {
                        ui.colored_label(pal.dim, format!("… and {} more", names.len() - 6));
                    }
                });
                if let Some(problem) = &problem {
                    ui.colored_label(pal.error, problem);
                }
                let ready = problem.is_none() && changes > 0;
                button_row(ui, |ui| {
                    let go = Button::new(egui::RichText::new("Rename").color(Color32::WHITE)).fill(pal.accent);
                    if (ui.add_enabled(ready, go).clicked() || (enter && ready)) && ready {
                        actions.push(Action::ApplyBulkRename);
                    }
                    if ui.button("Cancel").clicked() {
                        actions.push(Action::CloseDialog);
                    }
                });
            }
            Dialog::Clash { names, moving, .. } => {
                let n = names.len();
                ui.heading(if n == 1 {
                    format!("“{}” is already here", names[0])
                } else {
                    format!("{} of these names are already here", fsx::fmt_count(n as u64))
                });
                if n > 1 {
                    ScrollArea::vertical().max_height(120.0).show(ui, |ui| {
                        for name in names {
                            ui.colored_label(pal.dim, name);
                        }
                    });
                }
                ui.label(format!("What should happen to the {} being {}?", if n == 1 { "item" } else { "items" }, if *moving { "moved" } else { "copied" }));
                ui.colored_label(pal.dim, "Replace swaps files and merges folders. Keep both adds a number to the new name.");
                let (r, s, k) = ctx.input(|i| (i.key_pressed(Key::R), i.key_pressed(Key::S), i.key_pressed(Key::K)));
                button_row(ui, |ui| {
                    if ui.button("Cancel").clicked() {
                        actions.push(Action::AnswerClash(None));
                    }
                    if ui.button("Keep both").on_hover_text("K").clicked() || k {
                        actions.push(Action::AnswerClash(Some(Clash::KeepBoth)));
                    }
                    if ui.button("Skip").on_hover_text("S").clicked() || s {
                        actions.push(Action::AnswerClash(Some(Clash::Skip)));
                    }
                    let replace = Button::new(egui::RichText::new("Replace").color(Color32::WHITE)).fill(pal.accent);
                    if ui.add(replace).on_hover_text("R").clicked() || r {
                        actions.push(Action::AnswerClash(Some(Clash::Replace)));
                    }
                });
            }
        }
    });
    if modal.should_close() {
        actions.push(Action::CloseDialog);
    }
}

// ---------------------------------------------------------------------------
// Settings screen
// ---------------------------------------------------------------------------

/// The parts of the app the settings screen edits.
struct SettingsParts<'a> {
    settings: &'a mut Settings,
    start_folder: &'a mut String,
    file: Option<&'a Path>,
}


/// A row of mutually exclusive choices.
fn choice<T: PartialEq + Copy>(ui: &mut Ui, value: &mut T, options: &[(&str, T)]) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        for (label, option) in options {
            changed |= ui.selectable_value(value, *option, *label).changed();
        }
    });
    changed
}

fn settings_screen(parts: SettingsParts<'_>, ui: &mut Ui, ctx: &Context, pal: &Pal, actions: &mut Vec<Action>, enter: bool) {
    let SettingsParts { settings: s, start_folder, file } = parts;
    ui.set_width(540.0);
    ui.heading("Settings");
    let mut changed = false;
    let heading = |ui: &mut Ui, text: &str| {
        ui.add_space(6.0);
        ui.label(egui::RichText::new(text.to_uppercase()).size(10.5).color(pal.dim));
    };

    let max_h = (ctx.content_rect().height() - 190.0).max(160.0);
    ScrollArea::vertical().max_height(max_h).auto_shrink([false, true]).show(ui, |ui| {
        heading(ui, "Appearance");
        egui::Grid::new("settings-look").num_columns(2).spacing(vec2(22.0, 10.0)).show(ui, |ui| {
            ui.label("Theme");
            changed |= choice(ui, &mut s.theme, &[("Match system", ThemeChoice::System), ("Light", ThemeChoice::Light), ("Dark", ThemeChoice::Dark)]);
            ui.end_row();

            ui.label("Accent colour");
            ui.horizontal(|ui| {
                for (name, color) in ACCENTS {
                    let (r, resp) = ui.allocate_exact_size(vec2(24.0, 24.0), Sense::click());
                    let fill = Color32::from_rgb(color[0], color[1], color[2]);
                    ui.painter().circle_filled(r.center(), 8.0, fill);
                    if s.accent == color {
                        ui.painter().circle_stroke(r.center(), 11.0, Stroke::new(1.5, pal.text));
                    }
                    if resp.on_hover_text(name).clicked() {
                        s.accent = color;
                        changed = true;
                    }
                }
            });
            ui.end_row();

            ui.label("Row height");
            changed |= choice(ui, &mut s.density, &[("Compact", Density::Compact), ("Normal", Density::Normal), ("Roomy", Density::Roomy)]);
            ui.end_row();

            ui.label("Interface size");
            let mut percent = (s.zoom * 100.0).round() as i32;
            if choice(ui, &mut percent, &[("80%", 80), ("90%", 90), ("100%", 100), ("110%", 110), ("125%", 125), ("150%", 150)]) {
                s.zoom = percent as f32 / 100.0;
                changed = true;
            }
            ui.end_row();

            ui.label("Dates");
            changed |= choice(ui, &mut s.date, &[("2026-12-31", DateStyle::Iso), ("31/12/2026", DateStyle::DayFirst), ("12/31/2026", DateStyle::MonthFirst)]);
            ui.end_row();

            if cfg!(windows) {
                ui.label("File icons");
                changed |= ui.checkbox(&mut s.system_icons, "Show the real icon of each file type").changed();
                ui.end_row();
            }
        });

        heading(ui, "Behaviour");
        egui::Grid::new("settings-behaviour").num_columns(2).spacing(vec2(22.0, 10.0)).show(ui, |ui| {
            ui.label("Open Blitz in");
            ui.vertical(|ui| {
                let mut kind = match s.start {
                    StartIn::Home => 0,
                    StartIn::Last => 1,
                    StartIn::Folder(_) => 2,
                };
                let picked = choice(ui, &mut kind, &[("Home", 0), ("Where I left off", 1), ("This folder:", 2)]);
                let mut typed = false;
                if kind == 2 {
                    let edit = TextEdit::singleline(start_folder).id(start_folder_id()).hint_text("Folder path").desired_width(330.0);
                    typed = ui.add(edit).changed();
                }
                if picked || typed {
                    s.start = match kind {
                        0 => StartIn::Home,
                        1 => StartIn::Last,
                        _ => StartIn::Folder(platform::normalize_input(start_folder)),
                    };
                    changed = true;
                }
            });
            ui.end_row();

            ui.label("Hidden items");
            changed |= ui.checkbox(&mut s.show_hidden, "Show hidden files and folders").changed();
            ui.end_row();

            ui.label("Recycle bin");
            changed |= ui.checkbox(&mut s.confirm_recycle, "Ask before sending items to the recycle bin").changed();
            ui.end_row();

            ui.label("Undo permanent delete");
            changed |= choice(ui, &mut s.hold_minutes, &[("Off", 0), ("1 min", 1), ("10 min", 10), ("1 hour", 60)]);
            ui.end_row();

            ui.label("Windows");
            changed |= ui
                .checkbox(&mut s.single_instance, "Keep one window: opening another folder adds a tab")
                .on_hover_text("Takes effect the next time Blitz starts")
                .changed();
            ui.end_row();
        });

        if !s.pinned.is_empty() {
            heading(ui, "Pinned folders");
            let mut unpin = None;
            for folder in &s.pinned {
                ui.horizontal(|ui| {
                    if ui.small_button("Unpin").clicked() {
                        unpin = Some(folder.clone());
                    }
                    ui.label(folder.to_string_lossy());
                });
            }
            if let Some(folder) = unpin {
                actions.push(Action::TogglePin(folder));
            }
        }

        heading(ui, "Settings file");
        match file {
            Some(path) => {
                ui.add(egui::Label::new(egui::RichText::new(path.to_string_lossy()).monospace().size(12.0)).wrap());
                ui.colored_label(pal.dim, "Plain text: you can edit it by hand. Use Reload after saving it.");
                ui.horizontal(|ui| {
                    if ui.button("Open file").clicked() {
                        actions.push(Action::RevealSettings(false));
                    }
                    if ui.button("Open folder").clicked() {
                        actions.push(Action::RevealSettings(true));
                    }
                    if ui.button("Reload from file").clicked() {
                        actions.push(Action::ReloadSettings);
                    }
                });
            }
            None => {
                ui.colored_label(pal.dim, "No settings folder is available on this system.");
            }
        }
    });

    button_row(ui, |ui| {
        if ui.button("Close").clicked() || (enter && !ui.memory(|m| m.has_focus(start_folder_id()))) {
            actions.push(Action::CloseDialog);
        }
        if ui.button("Reset to defaults").clicked() {
            actions.push(Action::ResetSettings);
        }
    });
    if changed {
        actions.push(Action::SettingsChanged);
    }
}

// ---------------------------------------------------------------------------
// Preview pane
// ---------------------------------------------------------------------------

fn preview_pane(app: &mut App, ui: &mut Ui, pal: &Pal) {
    let ctx = ui.ctx().clone();
    let edge = ui.max_rect();
    ui.painter().vline(edge.left() + 0.5, edge.y_range(), Stroke::new(1.0, pal.border));

    let tab = &app.tabs[app.active];
    let chosen = tab.single_selected();
    let subject = chosen.map(|vi| {
        let e = tab.entry(vi);
        Subject { path: tab.entry_path(vi), modified: e.modified, size: e.size, is_dir: e.is_dir(), kind: fsx::kind_of(e) }
    });
    app.preview.show(subject, &ctx);
    let content = &app.preview.content;

    Frame::new().inner_margin(Margin::same(14)).show(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 8.0;
        let title = |ui: &mut Ui, text: &str| {
            ui.add(egui::Label::new(egui::RichText::new(text).size(15.0).color(pal.text)).wrap());
        };
        let Some(vi) = chosen else {
            // Nothing or several things selected: a summary instead.
            if tab.sel_count > 1 {
                title(ui, &format!("{} items selected", fsx::fmt_count(tab.sel_count as u64)));
                if tab.sel_size > 0 {
                    ui.colored_label(pal.dim, fsx::fmt_size(tab.sel_size));
                }
            } else {
                title(ui, &tab.title());
                ui.colored_label(pal.dim, format!("{} items", fsx::fmt_count(tab.view.len() as u64)));
                ui.colored_label(pal.faint.lerp_to_gamma(pal.dim, 0.5), "Select a file to preview it.");
            }
            return;
        };
        let e = tab.entry(vi);
        let width = ui.available_width();
        let tall = (ui.available_height() * 0.62).max(120.0);

        match content {
            Content::Picture(texture) => {
                let size = texture.size_vec2();
                let scale = (width / size.x).min(tall / size.y).min(1.0);
                let (slot, _) = ui.allocate_exact_size(vec2(width, (size.y * scale).max(40.0)), Sense::hover());
                let image = Rect::from_center_size(slot.center(), size * scale);
                ui.painter().image(texture.id(), image, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
                ui.painter().rect_stroke(image, 0.0, Stroke::new(1.0, pal.border), StrokeKind::Outside);
            }
            Content::Text { text, truncated } => {
                Frame::new().fill(pal.field).stroke(Stroke::new(1.0, pal.border)).corner_radius(6.0).inner_margin(Margin::same(8)).show(ui, |ui| {
                    ScrollArea::vertical().id_salt("preview-text").max_height(tall).auto_shrink([false, true]).show(ui, |ui| {
                        ui.add(egui::Label::new(egui::RichText::new(text).monospace().size(12.0).color(pal.text)).wrap());
                    });
                });
                if *truncated {
                    ui.colored_label(pal.faint.lerp_to_gamma(pal.dim, 0.5), "Showing the beginning of the file.");
                }
            }
            other => {
                let (slot, _) = ui.allocate_exact_size(vec2(width, 112.0), Sense::hover());
                icons::file(ui.painter(), fsx::kind_of(e), icons::centered(slot, 88.0), pal.dark, false);
                if let Content::Folder { items, more } = other {
                    let count = format!("{}{} items inside", fsx::fmt_count(*items as u64), if *more { "+" } else { "" });
                    ui.vertical_centered(|ui| ui.colored_label(pal.dim, count));
                }
            }
        }

        ui.add_space(4.0);
        title(ui, e.fname());
        egui::Grid::new("preview-details").num_columns(2).spacing(vec2(14.0, 6.0)).show(ui, |ui| {
            let row = |ui: &mut Ui, key: &str, value: String| {
                ui.colored_label(pal.dim, key);
                ui.add(egui::Label::new(value).wrap());
                ui.end_row();
            };
            row(ui, "Type", fsx::type_name(e).into_owned());
            if !e.is_dir() {
                row(ui, "Size", format!("{}  ({} bytes)", fsx::fmt_size(e.size), fsx::fmt_count(e.size)));
            }
            if e.modified != fsx::NO_TIME {
                row(ui, "Modified", fsx::fmt_time(e.modified));
            }
            if !e.parent_rel().is_empty() {
                row(ui, "Folder", e.parent_rel().to_string());
            }
        });
    });
}
