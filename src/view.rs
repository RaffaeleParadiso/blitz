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

use crate::app::{
    Action, App, Band, Dialog, DragState, Pal, address_id, bulk_id, network_id, password_id, pin_field_id, preview_find_id, preview_page_id, rename_id, search_id,
    start_folder_id, text_focused,
};
use crate::keys::Command;
use crate::fsx::{self, SortKey};
use crate::icons::{self, Glyph};
use crate::ops::Clash;
use crate::platform::{self, Place, PlaceIcon};
use crate::preview::{Content, FindNote, Preview, Subject};
use crate::settings::{ACCENTS, DateStyle, Density, Settings, SideSection, StartIn, ThemeChoice, ViewMode};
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
        // As wide as the user drags it, as long as the sidebar and a strip of the list stay.
        let widest = (ctx.content_rect().width() - 380.0).max(320.0);
        SidePanel::right("preview")
            .resizable(true)
            .default_width(320.0)
            .width_range(220.0..=widest)
            .frame(plain(pal.panel))
            .show_separator_line(false)
            .show(ctx, |ui| {
                // A panel takes the width of what it holds. The pane keeps the
                // width the user gave it instead, whatever it shows: so it is
                // drawn in a region of its own that the panel does not measure.
                let rect = ui.max_rect();
                ui.expand_to_include_rect(rect);
                let mut pane = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                pane.set_clip_rect(rect);
                preview_pane(app, &mut pane, pal);
            });
    }

    CentralPanel::default().frame(plain(pal.bg)).show(ctx, |ui| central(app, ui, pal, actions));

    drag_feedback(app, ctx, pal, actions);
    transfers(app, ctx, pal, actions);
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
            label = if tab.everywhere.is_some() { "Search everywhere".to_string() } else { format!("Search in {label}") };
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
        resp.on_hover_text(platform::path_text(&tab.path));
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

        let toggles_w = 162.0;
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

        // Two panes.
        let split = app.pane.is_some();
        let (r, resp) = ui.allocate_exact_size(vec2(30.0, 28.0), Sense::click());
        if split {
            ui.painter().rect_filled(r, 6.0, pal.sel);
        } else if resp.hovered() {
            ui.painter().rect_filled(r, 6.0, pal.hover);
        }
        icons::glyph(ui.painter(), Glyph::Split, icons::centered(r, 16.0), if split { pal.accent } else { pal.dim });
        if resp.on_hover_text("Two panes side by side (F8)").clicked() {
            actions.push(Action::ToggleSplit);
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
    if crate::remote::is_remote(path) && !crate::onedrive::is(path) {
        // "sftp:" by itself is not a place; the trail starts at the server.
        // OneDrive's own top is one, and starts its trail.
        chain.pop();
    }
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
    let lit = focused || tab.search.is_some() || tab.everywhere.is_some();
    p.rect_filled(rect, 6.0, pal.field);
    p.rect_stroke(rect, 6.0, Stroke::new(1.0, if lit { pal.accent } else { pal.border }), StrokeKind::Inside);
    let icon_r = Rect::from_min_size(rect.min, vec2(30.0, rect.height()));
    icons::glyph(&p, Glyph::Search, icons::centered(icon_r, 14.0), if lit { pal.accent } else { pal.dim });

    let has_text = !tab.filter.is_empty();
    let inner = Rect::from_min_max(
        pos2(rect.left() + 29.0, rect.top() + 2.0),
        pos2(rect.right() - if has_text { 26.0 } else { 8.0 }, rect.bottom() - 2.0),
    );
    let hint = if tab.everywhere.is_some() {
        "Search the whole computer".to_string()
    } else if tab.path.as_os_str().is_empty() {
        "Filter".to_string()
    } else {
        format!("Search {}", tab.title())
    };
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

/// Where a sidebar entry comes from, which decides what its menu offers.
#[derive(Clone, Copy, PartialEq)]
enum SideKind {
    /// Found by Blitz itself: known folders, drives, the other system, cloud folders, mounted shares.
    Found,
    Pinned,
    Recent,
    /// A network place the user added.
    Network,
}

/// One line of a sidebar menu.
fn side_item(ui: &mut Ui, label: &str, actions: &mut Vec<Action>, action: Action) {
    if ui.button(label).clicked() {
        actions.push(action);
        ui.close();
    }
}

fn sidebar(app: &mut App, ui: &mut Ui, pal: &Pal, actions: &mut Vec<Action>) {
    let current = app.tab().path.clone();
    let in_search = app.tab().search.is_some();
    let drag = &mut app.drag;
    let settings = &app.settings;
    let pins = &settings.pinned;
    let saved_network = &settings.network;
    // What Blitz finds by itself, minus the entries taken out of the sidebar.
    let kept = |found: &[Place]| -> Vec<Place> { found.iter().filter(|p| !settings.removed_from_sidebar(&p.path)).cloned().collect() };
    // Saved network places, then shares the system has mounted.
    let mut network: Vec<Place> = saved_network.iter().map(|p| Place { label: platform::place_label(p), path: p.clone(), icon: PlaceIcon::Network }).collect();
    network.extend(kept(&app.side.mounted).into_iter().filter(|m| !saved_network.contains(&m.path)));
    let folder = |p: &PathBuf| Place { label: platform::display_name(p), path: p.clone(), icon: PlaceIcon::Folder };
    // A pinned folder that is also a known place keeps that place's name and icon.
    let pinned: Vec<Place> = pins.iter().map(|p| app.side.places.iter().find(|known| known.path == *p).cloned().unwrap_or_else(|| folder(p))).collect();
    let recent: Vec<Place> = settings.recent.iter().filter(|p| !pins.contains(p) && **p != current).map(folder).collect();
    let groups = [
        (SideSection::Places, kept(&app.side.places)),
        (SideSection::Pinned, pinned),
        (SideSection::Drives, kept(&app.side.drives)),
        (SideSection::Extra, kept(&app.side.extra)),
        (SideSection::Cloud, kept(&app.side.cloud)),
        (SideSection::Recent, recent),
        (SideSection::Network, network),
    ];
    ScrollArea::vertical().id_salt("sidebar-scroll").auto_shrink([false, false]).show(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 1.0;
        ui.add_space(8.0);
        for (section, places) in &groups {
            let section = *section;
            if places.is_empty() || !settings.section_shown(section) {
                continue;
            }
            // The first group (Home, Desktop...) needs no title.
            if section != SideSection::Places {
                ui.add_space(10.0);
                let (r, header) = ui.allocate_exact_size(vec2(ui.available_width(), 20.0), Sense::click());
                ui.painter().text(
                    pos2(r.left() + 16.0, r.center().y),
                    Align2::LEFT_CENTER,
                    section.title().to_uppercase(),
                    FontId::proportional(10.5),
                    pal.faint.lerp_to_gamma(pal.dim, 0.5),
                );
                header.context_menu(|ui| {
                    if section == SideSection::Recent {
                        side_item(ui, "Clear the list", actions, Action::ForgetRecent(None));
                    }
                    side_item(ui, "Hide this section", actions, Action::SidebarSection(section, false));
                    ui.separator();
                    side_item(ui, "Sidebar settings…", actions, Action::OpenSettings);
                });
            }
            for (index, place) in places.iter().enumerate() {
                let kind = match section {
                    SideSection::Pinned => SideKind::Pinned,
                    SideSection::Recent => SideKind::Recent,
                    SideSection::Network if saved_network.contains(&place.path) => SideKind::Network,
                    _ => SideKind::Found,
                };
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
                // "This PC" has no path of its own: it cannot open in a tab or be pinned, only removed.
                let real = !place.path.as_os_str().is_empty();
                resp.context_menu(|ui| {
                    let path = place.path.clone();
                    if real {
                        side_item(ui, "Open in new tab", actions, Action::NewTabAt(path.clone()));
                    }
                    match kind {
                        SideKind::Pinned => {
                            if index > 0 {
                                side_item(ui, "Move up", actions, Action::MovePin(path.clone(), true));
                            }
                            if index + 1 < places.len() {
                                side_item(ui, "Move down", actions, Action::MovePin(path.clone(), false));
                            }
                            side_item(ui, "Remove from sidebar", actions, Action::TogglePin(path));
                        }
                        SideKind::Recent => {
                            side_item(ui, "Pin to sidebar", actions, Action::TogglePin(path.clone()));
                            side_item(ui, "Remove from Recent", actions, Action::ForgetRecent(Some(path)));
                        }
                        SideKind::Found | SideKind::Network => {
                            if real && !pins.contains(&path) {
                                side_item(ui, "Pin to sidebar", actions, Action::TogglePin(path.clone()));
                            }
                            let remove = if kind == SideKind::Network { Action::RemoveNetwork(path) } else { Action::SidebarRemove(path) };
                            side_item(ui, "Remove from sidebar", actions, remove);
                        }
                    }
                    ui.separator();
                    side_item(ui, "Sidebar settings…", actions, Action::OpenSettings);
                });
                if real {
                    resp.on_hover_text(platform::path_text(&place.path));
                }
            }
        }
        if settings.section_shown(SideSection::Network) {
            ui.add_space(2.0);
            let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::click());
            let r = Rect::from_min_max(pos2(r.left() + 6.0, r.top()), pos2(r.right() - 7.0, r.bottom()));
            if resp.hovered() {
                ui.painter().rect_filled(r, 6.0, pal.hover);
            }
            icons::glyph(ui.painter(), Glyph::Plus, icons::centered(Rect::from_min_size(pos2(r.left() + 8.0, r.top()), vec2(18.0, r.height())), 12.0), pal.dim);
            text_in(ui.painter(), Rect::from_min_max(pos2(r.left() + 34.0, r.top()), pos2(r.right() - 6.0, r.bottom())), "Add network place…", FontId::proportional(12.5), pal.dim, false);
            if resp.clicked() {
                actions.push(Action::AddNetwork);
            }
        }
        ui.add_space(8.0);
        // The empty space below the entries leads to the settings too.
        let rest = ui.clip_rect().bottom() - ui.cursor().top();
        if rest > 12.0 {
            let (_, empty) = ui.allocate_exact_size(vec2(ui.available_width(), rest), Sense::click());
            empty.context_menu(|ui| side_item(ui, "Sidebar settings…", actions, Action::OpenSettings));
        }
    });
}

// ---------------------------------------------------------------------------
// Status bar
// ---------------------------------------------------------------------------

/// What the index of the whole computer is doing, for the status bar.
fn index_note(index: &crate::index::Index) -> Option<String> {
    match index.status() {
        // With the index of the last run at hand, searches are answered while the disks are read again.
        crate::index::Status::Building { seen } if index.built() => Some(format!("results from the saved index  ·  reading the disks again… {} names so far", fsx::fmt_count(seen))),
        crate::index::Status::Building { seen } => Some(format!("reading the disks… {} names so far", fsx::fmt_count(seen))),
        crate::index::Status::Ready { entries, took } => Some(format!("{} names indexed in {}", fsx::fmt_count(entries), fsx::fmt_duration(took))),
        crate::index::Status::Empty => None,
    }
}

fn status_bar(app: &mut App, ui: &mut Ui, pal: &Pal, actions: &mut Vec<Action>) {
    let rect = ui.max_rect();
    let p = ui.painter().clone();
    let font = FontId::proportional(12.0);
    let tab = app.tab();
    let shown = tab.view.len() as u64;

    let mut left = if let Some(q) = &tab.search {
        let mut s = format!("{} {}{} “{q}”", fsx::fmt_count(shown), if tab.search_inside { "file" } else { "result" }, match (tab.search_inside, shown == 1) { (true, true) => " containing", (true, false) => "s containing", (false, true) => " for", (false, false) => "s for" });
        if tab.everywhere.is_some() {
            s.push_str(" on this computer");
        }
        if tab.loading {
            s.push_str("  ·  searching…");
        } else if tab.truncated {
            s.push_str(if tab.everywhere.is_some() { "  ·  showing the best matches only" } else { "  ·  stopped at the result limit" });
        }
        if tab.everywhere.is_some() {
            if let Some(note) = index_note(&app.index) {
                s.push_str("  ·  ");
                s.push_str(&note);
            }
        }
        s
    } else if tab.everywhere.is_some() {
        match index_note(&app.index) {
            Some(note) => format!("Type a name to search the whole computer  ·  {note}"),
            None => "Type a name to search the whole computer".to_string(),
        }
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
        // One item picked in a cloud folder: what its mark means, in words.
        if let (1, Some(vi), None) = (tab.sel_count, tab.focus, &tab.search) {
            if let Some((state, program)) = tab.view.get(vi).map(|_| tab.entry(vi)).filter(|e| e.selected).and_then(|e| app.cloud.peek(&tab.path, e.fname())) {
                left.push_str(&format!("  ·  {program}: {}", state.label()));
            }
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

/// Draws the listing of tab `ti` into `ui`. With two panes this runs twice
/// per frame; only the pane holding the active tab reacts to the keyboard.
fn file_list(app: &mut App, ui: &mut Ui, pal: &Pal, actions: &mut Vec<Action>, ti: usize) {
    let is_active = ti == app.active;
    // Anything this pane asks for must first make it the active one.
    let first_action = actions.len();
    let mut touched = false;
    let ctx = ui.ctx().clone();
    ui.spacing_mut().item_spacing = Vec2::ZERO;
    let typing = text_focused(&ctx) || !is_active;
    // Measuring a folder on a server would mean listing everything below it over the network.
    let show_sizes = !app.tabs[ti].remote && app.settings.sizes_shown_in(&app.tabs[ti].path);
    let mut menu = menu_info(app);
    menu.folder_sizes = show_sizes;
    let icons_mode = menu.view == ViewMode::Icons;
    let icon = app.settings.icon_size;
    let row_h = app.settings.density.row_height();
    // Real file-type icons come from the system; elsewhere the drawn ones are used.
    // Windows would take the address of a file on a server for a web link and
    // hand out the browser's icon, so there those files get the drawn icons.
    let system_icons = app.settings.system_icons && !(cfg!(windows) && app.tabs[ti].remote);
    let whole = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));

    let (header_rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), HEADER_H), Sense::hover());
    let cols = Cols::new(header_rect, &app.settings.col_w);
    header(ui, pal, header_rect, &cols, &app.tabs[ti], &mut app.settings.col_w, actions);

    let body = ui.available_rect_before_wrap();
    let n = app.tabs[ti].view.len();
    let geom = if icons_mode {
        let usable = body.width() - SCROLL_W - 8.0;
        let count = (usable / (icon + 30.0)).floor().max(1.0) as usize;
        Geom { n, cols: count, cell: vec2(usable / count as f32, icon + 50.0), left: 4.0 }
    } else {
        Geom { n, cols: 1, cell: vec2(body.width(), row_h), left: 0.0 }
    };
    if is_active {
        app.grid_cols = geom.cols;
        app.page_rows = ((body.height() / geom.cell.y) as usize).max(1);
    }

    let tab = &mut app.tabs[ti];
    let dir_sizes = &mut app.dir_sizes;
    let mut sized: Vec<(usize, u64)> = Vec::new();
    let band = &mut app.band;
    let drag = &mut app.drag;
    let thumbs = &mut app.thumbs;
    let cloud = &mut app.cloud;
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
        touched |= resp.clicked() || resp.secondary_clicked() || resp.middle_clicked() || resp.drag_started();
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
                    None => *band = Some(Band { start: start - origin, tab: tab.id, additive: mods.command }),
                }
            }
        }

        let mut band_rect = None;
        if let Some(b) = band.as_ref().filter(|b| b.tab == tab.id) {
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
        // How the rows on screen stand with their cloud, where a sync program
        // can be asked (Linux). Search results come from many folders and are left alone.
        let synced = if cfg!(unix) && draggable && !tab.remote && tab.archive.is_none() && tab.search.is_none() && tab.everywhere.is_none() {
            cloud.marks(&ctx, &tab.path, (first..last).map(|vi| tab.entry(vi).fname()))
        } else {
            Default::default()
        };
        if let Some(wait) = synced.again {
            ctx.request_repaint_after(wait);
        }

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
                // Never touch the contents of a cloud file that is not downloaded: that would fetch it.
                if thumbs::wanted(kind, e.ext()) && e.flags & fsx::F_ONLINE == 0 && tab.archive.is_none() && !tab.remote {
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
                if e.flags & fsx::F_ONLINE != 0 {
                    let corner = Rect::from_min_size(art.right_bottom() - vec2(22.0, 22.0), vec2(16.0, 16.0));
                    icons::online_badge(&p, corner, pal.accent, if e.selected { pal.sel } else { pal.bg });
                } else if let Some(state) = synced.get(vi - first) {
                    let corner = Rect::from_min_size(art.right_bottom() - vec2(22.0, 22.0), vec2(16.0, 16.0));
                    icons::sync_badge(&p, corner, state, pal.dark, pal.accent, if e.selected { pal.sel } else { pal.bg });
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
            if e.flags & fsx::F_ONLINE != 0 {
                let corner = Rect::from_min_size(icon_r.center() + vec2(1.0, 0.0), vec2(9.0, 9.0));
                icons::online_badge(&p, corner, pal.accent, if e.selected { pal.sel } else { pal.bg });
            } else if let Some(state) = synced.get(vi - first) {
                let corner = Rect::from_min_size(icon_r.center() + vec2(1.0, 0.0), vec2(9.0, 9.0));
                icons::sync_badge(&p, corner, state, pal.dark, pal.accent, if e.selected { pal.sel } else { pal.bg });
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
                if e.is_dir() && e.flags & fsx::F_DRIVE == 0 {
                    // A folder's size takes a walk of everything inside it, so it is opt-in.
                    if e.flags & fsx::F_SIZED != 0 {
                        text_in(&p, line(l + 6.0, r - 12.0), &fsx::fmt_size(e.size), small.clone(), pal.dim, true);
                    } else if show_sizes && tab.search.is_none() {
                        match dir_sizes.get(&fsx::entry_path(&tab.path, e), e.modified, &ctx) {
                            Some(size) => sized.push((tab.view[vi] as usize, size)),
                            None => {
                                text_in(&p, line(l + 6.0, r - 12.0), "…", small.clone(), pal.faint, true);
                            }
                        }
                    }
                } else {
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
    // Folder sizes that were already known: write them into the rows. In a
    // list ordered by size that moves rows, so the next frame draws it anew.
    if tab.set_known_sizes(&sized, app.settings.show_hidden, &mut |folder, modified| dir_sizes.known(folder, modified)) {
        ctx.request_repaint();
    }
    if touched && !is_active {
        actions.insert(first_action, Action::FocusPane(ti));
    }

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
    view: ViewMode,
    two_panes: bool,
    pinned: Vec<PathBuf>,
    /// Folder sizes are shown in the folder the menu is for.
    folder_sizes: bool,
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

    // On a server: what works over the connection, and nothing that needs the files here.
    if tab.remote {
        if tab.sel_count > 0 {
            let single = tab.single_selected();
            item(ui, "Open", "Enter", single.is_some(), Action::OpenSelection);
            if let Some(vi) = single.filter(|&vi| tab.entry(vi).is_dir()) {
                item(ui, "Open in new tab", "Middle-click", true, Action::NewTabAt(tab.entry_path(vi)));
                let folder = tab.entry_path(vi);
                let label = if info.pinned.contains(&folder) { "Unpin from sidebar" } else { "Pin to sidebar" };
                item(ui, label, "", true, Action::TogglePin(folder));
            }
            ui.separator();
            item(ui, "Cut", "Ctrl+X", true, Action::Cut);
            item(ui, "Copy", "Ctrl+C", true, Action::Copy);
            item(ui, "Copy address", "Ctrl+Shift+C", true, Action::CopyPath);
            if info.two_panes {
                item(ui, "Copy to other pane", "F6", true, Action::ToOtherPane { moving: false });
            }
            ui.separator();
            item(ui, "Rename", "F2", single.is_some(), Action::Rename);
            item(ui, if crate::onedrive::is(&tab.path) { "Delete from OneDrive" } else { "Delete from the server" }, "Del", true, Action::Delete { permanent: true });
        } else {
            item(ui, "Paste", "Ctrl+V", info.can_paste, Action::Paste);
            item(ui, "New folder", "Ctrl+Shift+N", true, Action::NewFolder);
            item(ui, "Select all", "Ctrl+A", !tab.view.is_empty(), Action::SelectAll);
            ui.separator();
            item(ui, "Copy address", "", true, Action::CopyPath);
            item(ui, "Refresh", "F5", true, Action::Refresh);
            item(ui, "Settings…", "Ctrl+,", true, Action::OpenSettings);
        }
        return;
    }

    // Inside an archive: look, copy out, extract; and a zip can be changed.
    if let Some((archive, _)) = &tab.archive {
        let writable = archive.file_name().is_some_and(|n| crate::archive::can_change(&n.to_string_lossy()));
        if tab.sel_count > 0 {
            item(ui, "Open", "Enter", tab.single_selected().is_some(), Action::OpenSelection);
            if let Some(vi) = tab.single_selected().filter(|&vi| tab.entry(vi).is_dir()) {
                item(ui, "Open in new tab", "Middle-click", true, Action::NewTabAt(tab.entry_path(vi)));
            }
            ui.separator();
            item(ui, "Copy", "Ctrl+C", true, Action::Copy);
            if info.two_panes {
                item(ui, "Extract to other pane", "F6", true, Action::ToOtherPane { moving: false });
            }
            item(ui, "Extract next to the archive", "", true, Action::Extract);
            if writable {
                ui.separator();
                item(ui, "Rename", "F2", tab.single_selected().is_some(), Action::Rename);
                item(ui, "Delete from the archive", "Del", true, Action::Delete { permanent: true });
            }
        } else {
            item(ui, "Extract everything next to the archive", "", true, Action::Extract);
            item(ui, "Select all", "Ctrl+A", !tab.view.is_empty(), Action::SelectAll);
            if writable {
                ui.separator();
                item(ui, "Paste into the archive", "Ctrl+V", info.can_paste, Action::Paste);
                item(ui, "New folder", "Ctrl+Shift+N", true, Action::NewFolder);
            }
            ui.separator();
            item(ui, "Refresh", "F5", true, Action::Refresh);
            item(ui, "Settings…", "Ctrl+,", true, Action::OpenSettings);
        }
        return;
    }

    if tab.sel_count > 0 {
        let single = tab.single_selected();
        item(ui, "Open", "Enter", true, Action::OpenSelection);
        if let Some(vi) = single.filter(|&vi| cfg!(windows) && !tab.entry(vi).is_dir()) {
            item(ui, "Open with…", "", true, Action::OpenWith(tab.entry_path(vi)));
        }
        // Linux has no chooser of its own to show: list the programs installed for this kind of file.
        if let Some(vi) = single.filter(|&vi| cfg!(unix) && !tab.entry(vi).is_dir()) {
            let openers = platform::file_openers(tab.entry(vi).fname());
            if !openers.is_empty() {
                let file = tab.entry_path(vi);
                ui.menu_button("Open with", |ui| {
                    for (index, label) in openers {
                        item(ui, label, "", true, Action::OpenFileWith(file.clone(), index));
                    }
                });
            }
        }
        // A folder has no chooser in the system: list the programs registered for folders.
        if let Some(vi) = single.filter(|&vi| tab.entry(vi).is_dir() && !platform::folder_openers().is_empty()) {
            let folder = tab.entry_path(vi);
            ui.menu_button("Open with", |ui| {
                for (index, opener) in platform::folder_openers().iter().enumerate() {
                    item(ui, &opener.label, "", true, Action::OpenFolderWith(folder.clone(), index));
                }
            });
        }
        if let Some(vi) = single.filter(|&vi| !tab.entry(vi).is_dir() && crate::arcview::can_browse(tab.entry(vi).fname())) {
            item(ui, "Open in new tab", "Middle-click", true, Action::NewTabAt(tab.entry_path(vi)));
        }
        if let Some(vi) = single {
            if tab.entry(vi).is_dir() {
                item(ui, "Open in new tab", "Middle-click", true, Action::NewTabAt(tab.entry_path(vi)));
                item(ui, "Open in terminal", "", true, Action::Terminal(Some(tab.entry_path(vi))));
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
        if info.two_panes {
            item(ui, "Copy to other pane", "F6", in_folder, Action::ToOtherPane { moving: false });
            item(ui, "Move to other pane", "Shift+F6", in_folder, Action::ToOtherPane { moving: true });
        }
        ui.separator();
        let any_archive = tab.view.iter().map(|&i| &tab.entries[i as usize]).any(|e| e.selected && !e.is_dir() && crate::archive::format_of(e.fname()).is_some());
        if any_archive {
            item(ui, "Extract here", "", in_folder, Action::Extract);
        }
        if in_folder && !searching {
            ui.menu_button("Compress to", |ui| {
                for (format, ending) in crate::archive::PACK_FORMATS {
                    item(ui, &ending[1..], "", true, Action::Compress(format));
                }
            });
        }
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
        if info.view != ViewMode::Details {
            item(ui, "View as details", "Ctrl+1", true, Action::SetView(ViewMode::Details));
        }
        if info.view != ViewMode::Icons {
            item(ui, "View as icons", "Ctrl+2", true, Action::SetView(ViewMode::Icons));
        }
        if info.view != ViewMode::Map {
            item(ui, "View as size map", "Ctrl+3", true, Action::SetView(ViewMode::Map));
        }
        item(ui, if info.two_panes { "One pane" } else { "Two panes" }, "F8", true, Action::ToggleSplit);
        item(ui, if info.show_hidden { "Hide hidden items" } else { "Show hidden items" }, "Ctrl+H", true, Action::ToggleHidden);
        item(ui, if info.folder_sizes { "Hide folder sizes here" } else { "Show folder sizes here" }, "Ctrl+Shift+S", here, Action::FolderSizesHere);
        item(ui, "Refresh", "F5", true, Action::Refresh);
        ui.separator();
        item(ui, "Open terminal here", "Ctrl+Shift+T", in_folder, Action::Terminal(None));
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
    let in_archive = app.tabs[app.active].archive.is_some();
    let Some(dialog) = &mut app.dialog else { return };
    let enter = ctx.input(|i| i.key_pressed(Key::Enter));
    let frame = Frame::popup(&ctx.style()).inner_margin(Margin::same(20));
    let modal = Modal::new(egui::Id::new("blitz-dialog")).frame(frame).show(ctx, |ui| {
        ui.set_width(420.0);
        ui.spacing_mut().item_spacing.y = 8.0;
        match dialog {
            Dialog::Settings => {
                let parts = SettingsParts { settings: &mut app.settings, start_folder: &mut app.start_folder_text, pin_text: &mut app.pin_text, file: app.settings_path.as_deref(), capturing: app.capturing, drawn_with: &app.drawn_with };
                settings_screen(parts, ui, ctx, pal, actions, enter);
            }
            Dialog::ConfirmDelete { paths, permanent } => {
                let what = if paths.len() == 1 {
                    format!("“{}”", platform::display_name(&paths[0]))
                } else {
                    format!("{} items", fsx::fmt_count(paths.len() as u64))
                };
                if paths.first().is_some_and(|p| crate::onedrive::is(p)) {
                    ui.heading("Delete from OneDrive?");
                    ui.label(format!("{what} will go to the recycle bin of OneDrive, with everything inside."));
                    ui.colored_label(pal.dim, "Blitz cannot undo this. On onedrive.com it can be brought back from the recycle bin for a while.");
                } else if paths.first().is_some_and(|p| crate::remote::is_remote(p)) {
                    ui.heading("Delete from the server?");
                    ui.label(format!("{what} will be deleted on the server, with everything inside."));
                    ui.colored_label(pal.dim, "A server has no recycle bin: this cannot be undone.");
                } else if in_archive {
                    ui.heading("Delete from the archive?");
                    ui.label(format!("{what} will be removed from the archive."));
                    ui.colored_label(pal.dim, "This cannot be undone.");
                } else if *permanent {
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
            Dialog::AddNetwork { focus } => {
                ui.heading("Add a network place");
                let hint = if cfg!(windows) { r"\\server\share  or  sftp://user@server/folder" } else { "smb://server/share  or  sftp://user@server/folder" };
                let field = ui.add(TextEdit::singleline(&mut app.network_text).id(network_id()).desired_width(380.0).hint_text(hint));
                if std::mem::take(focus) {
                    field.request_focus();
                }
                ui.colored_label(
                    pal.dim,
                    if cfg!(windows) {
                        "A shared folder on another computer, such as \\\\server\\share or smb://server/share. It is added to the sidebar under Network."
                    } else {
                        "A shared folder such as smb://server/share (mounted through your desktop), or the path of a share that is already mounted."
                    },
                );
                ui.colored_label(pal.dim, "sftp://user@server/folder opens a folder on a computer you can reach with ssh, using your ssh keys and settings.");
                button_row(ui, |ui| {
                    let add = Button::new(egui::RichText::new("Add").color(Color32::WHITE)).fill(pal.accent);
                    if ui.add(add).clicked() || enter {
                        actions.push(Action::ConfirmNetwork);
                    }
                    if ui.button("Cancel").clicked() {
                        actions.push(Action::CloseDialog);
                    }
                });
            }
            Dialog::OneDrive { focus } => {
                ui.heading("OneDrive");
                let account = app.settings.onedrive_account.as_str();
                if app.signing_in.is_some() {
                    ui.label("Waiting for you to sign in in the browser…");
                    ui.colored_label(pal.dim, "Blitz never sees your password. Microsoft asks whether Blitz may read and change your files; that is all it is allowed to do.");
                    ui.colored_label(pal.dim, crate::onedrive::store::described());
                    let link = app.signing_in.as_ref().is_some_and(|waiting| waiting.link.lock().unwrap().is_some());
                    button_row(ui, |ui| {
                        if ui.button("Cancel").clicked() {
                            actions.push(Action::CloseDialog);
                        }
                        if link && ui.button("Copy the sign-in address").on_hover_text("If no browser opened, paste this address into one on this computer").clicked() {
                            actions.push(Action::OneDriveCopyLink);
                        }
                    });
                    ctx.request_repaint_after(std::time::Duration::from_millis(300));
                } else if !account.is_empty() {
                    ui.label(format!("Signed in as {account}."));
                    ui.colored_label(pal.dim, "Your OneDrive is a place in the sidebar. Nothing is synced: files are fetched when you open or copy them, and what you delete there goes to OneDrive's recycle bin.");
                    ui.colored_label(pal.dim, crate::onedrive::store::described());
                    button_row(ui, |ui| {
                        let open = Button::new(egui::RichText::new("Open OneDrive").color(Color32::WHITE)).fill(pal.accent);
                        if ui.add(open).clicked() || enter {
                            actions.push(Action::CloseDialog);
                            actions.push(Action::Navigate(crate::onedrive::root()));
                        }
                        if ui.button("Close").clicked() {
                            actions.push(Action::CloseDialog);
                        }
                        if ui.button("Sign out").on_hover_text("Makes this computer forget the sign-in. Your files stay where they are.").clicked() {
                            actions.push(Action::OneDriveSignOut);
                        }
                    });
                } else {
                    ui.label("Opens your OneDrive as a place in Blitz: browse it, open files, copy in both directions, rename and delete. Nothing is synced or kept on this computer.");
                    let known = crate::onedrive::app_id_ok(app.onedrive_text.trim()) || (app.onedrive_text.trim().is_empty() && crate::onedrive::has_app());
                    if !known {
                        ui.add_space(4.0);
                        ui.label("Microsoft wants to know which program is asking. Blitz has no application ID of its own yet, so it needs one you register (free, done once):");
                        for step in [
                            "1.  Sign in at entra.microsoft.com and go to Entra ID, App registrations, New registration.",
                            "2.  Supported account types: “Any Entra ID Tenant + Personal Microsoft accounts”. Then Register.",
                            "3.  Under Authentication, add the platform “Mobile and desktop applications” with the redirect URI  http://localhost",
                            "4.  Copy the “Application (client) ID” from the Overview page into the field below.",
                            "Registering needs an Azure account, which is free. The README has more on this.",
                        ] {
                            ui.colored_label(pal.dim, step);
                        }
                    }
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.label("Application ID");
                        let field = ui.add(TextEdit::singleline(&mut app.onedrive_text).desired_width(300.0).hint_text("00000000-0000-0000-0000-000000000000"));
                        if std::mem::take(focus) && !known {
                            field.request_focus();
                        }
                    });
                    if let Some(note) = &app.onedrive_note {
                        ui.colored_label(pal.error, note);
                    }
                    ui.colored_label(pal.dim, "Signing in happens in your browser, on Microsoft's own page. Blitz never sees your password.");
                    button_row(ui, |ui| {
                        let go = Button::new(egui::RichText::new("Sign in…").color(Color32::WHITE)).fill(pal.accent);
                        if (ui.add_enabled(known, go).clicked() || (enter && known)) && known {
                            actions.push(Action::OneDriveSignIn);
                        }
                        if ui.button("Cancel").clicked() {
                            actions.push(Action::CloseDialog);
                        }
                    });
                }
            }
            Dialog::Ask { question, focus } => {
                let said = question.prompt.trim();
                if question.yes_no() {
                    ui.heading("Trust this server?");
                    ui.label("ssh has not seen this server before, or cannot tell that it is the same one:");
                    ui.add(egui::Label::new(egui::RichText::new(said).monospace().size(12.0)).wrap());
                    ui.colored_label(pal.dim, "The fingerprint is how the server proves who it is. Go on only if it is the one you expect; ssh then remembers it.");
                    button_row(ui, |ui| {
                        // Deliberately not on Enter: trusting a server takes a click.
                        if ui.button("Trust and connect").clicked() {
                            actions.push(Action::AnswerSsh);
                        }
                        if ui.button("Cancel").clicked() {
                            actions.push(Action::CloseDialog);
                        }
                    });
                } else {
                    ui.heading("ssh asks");
                    ui.add(egui::Label::new(said).wrap());
                    let field = ui.add(TextEdit::singleline(&mut app.password_text).id(password_id()).password(true).desired_width(380.0));
                    if std::mem::take(focus) {
                        field.request_focus();
                    }
                    ui.colored_label(pal.dim, "The answer goes to ssh and is kept nowhere by Blitz.");
                    button_row(ui, |ui| {
                        let ok = Button::new(egui::RichText::new("Connect").color(Color32::WHITE)).fill(pal.accent);
                        if ui.add(ok).clicked() || enter {
                            actions.push(Action::AnswerSsh);
                        }
                        if ui.button("Cancel").clicked() {
                            actions.push(Action::CloseDialog);
                        }
                    });
                }
            }
            Dialog::Password { archive, wrong, focus, .. } => {
                ui.heading("Password needed");
                ui.label(format!("“{}” is protected by a password.", platform::display_name(archive)));
                if *wrong {
                    ui.colored_label(pal.error, "That password did not open it.");
                }
                let field = ui.add(TextEdit::singleline(&mut app.password_text).id(password_id()).password(true).desired_width(380.0).hint_text("Password"));
                if std::mem::take(focus) {
                    field.request_focus();
                }
                ui.colored_label(pal.dim, "Blitz keeps the password in memory until it closes, and stores it nowhere.");
                button_row(ui, |ui| {
                    let open = Button::new(egui::RichText::new("Open").color(Color32::WHITE)).fill(pal.accent);
                    if ui.add(open).clicked() || enter {
                        actions.push(Action::ConfirmPassword);
                    }
                    if ui.button("Cancel").clicked() {
                        actions.push(Action::CloseDialog);
                    }
                });
            }
            Dialog::Clash { items, choices, moving, .. } => {
                let n = items.len();
                ui.set_width(600.0);
                ui.heading(if n == 1 {
                    format!("“{}” is already here", items[0].name)
                } else {
                    format!("{} of these names are already here", fsx::fmt_count(n as u64))
                });
                ui.label(format!("What should happen to the {} being {}?", if n == 1 { "item" } else { "items" }, if *moving { "moved" } else { "copied" }));

                // One row per name: what is there now, what is coming, and an
                // optional choice for just that one.
                let describe = |side: (u64, i64), is_dir: bool| {
                    let when = if side.1 == i64::MIN { String::new() } else { fsx::fmt_time(side.1) };
                    if is_dir { when } else { format!("{}   {when}", fsx::fmt_size(side.0)) }
                };
                Frame::new().fill(pal.field).stroke(Stroke::new(1.0, pal.border)).corner_radius(6.0).inner_margin(Margin::same(8)).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ScrollArea::vertical().max_height(230.0).auto_shrink([false, true]).show(ui, |ui| {
                        egui::Grid::new("clash-rows").num_columns(4).spacing(vec2(14.0, 6.0)).show(ui, |ui| {
                            for label in ["Name", "Already here", "Coming in", "This one"] {
                                ui.colored_label(pal.dim, label);
                            }
                            ui.end_row();
                            for (item, choice) in items.iter().zip(choices.iter_mut()) {
                                ui.add(egui::Label::new(&item.name).truncate());
                                ui.colored_label(pal.dim, describe(item.existing, item.is_dir));
                                // The newer or larger side is easier to spot when it stands out.
                                let newer = item.incoming.1 > item.existing.1;
                                ui.colored_label(if newer { pal.text } else { pal.dim }, describe(item.incoming, item.is_dir));
                                let shown = match choice {
                                    None => "Same as the rest",
                                    Some(Clash::Replace) => "Replace",
                                    Some(Clash::Skip) => "Skip",
                                    _ => "Keep both",
                                };
                                egui::ComboBox::from_id_salt(("clash-choice", &item.name)).selected_text(shown).width(130.0).show_ui(ui, |ui| {
                                    ui.selectable_value(choice, None, "Same as the rest");
                                    ui.selectable_value(choice, Some(Clash::Replace), "Replace");
                                    ui.selectable_value(choice, Some(Clash::Skip), "Skip");
                                    ui.selectable_value(choice, Some(Clash::KeepBoth), "Keep both");
                                });
                                ui.end_row();
                            }
                        });
                    });
                });
                ui.colored_label(pal.dim, "Replace swaps files and merges folders. Keep both adds a number to the new name. The buttons decide for every item without its own choice.");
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
    /// The folder being typed to pin it to the sidebar.
    pin_text: &'a mut String,
    file: Option<&'a Path>,
    /// The command whose shortcut is waiting for a key press.
    capturing: Option<Command>,
    /// What draws the window.
    drawn_with: &'a str,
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
    let SettingsParts { settings: s, start_folder, pin_text, file, capturing, drawn_with } = parts;
    // Enter in the "add a folder" field adds the folder; it must not also close the screen.
    let mut pin_enter = false;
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

            ui.label("File icons");
            changed |= ui
                .checkbox(&mut s.system_icons, "Show the real icon of each file type")
                .on_hover_text(if cfg!(windows) { "The icons Windows itself shows for each kind of file." } else { "The icons of the desktop's icon theme. Where the theme has none for a kind of file, Blitz draws its own." })
                .changed();
            ui.end_row();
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

            ui.label("Folder sizes");
            changed |= ui
                .checkbox(&mut s.folder_sizes, "Work out and show the size of folders, everywhere")
                .on_hover_text("Reads everything inside each folder on screen, in the background. To switch them for one folder only, use its shortcut (Ctrl+Shift+S) while in that folder: the choice is remembered for that folder.")
                .changed();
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

            ui.label("Copying");
            changed |= ui
                .checkbox(&mut s.verify_copies, "Check every copied file against the original")
                .on_hover_text("Reads each file again after copying it and compares it with the original, so copies take about twice as long. A copy that differs is removed and reported. Moves to another drive are checked too, before the original is removed.")
                .changed();
            ui.end_row();

            ui.label("Searching");
            changed |= ui
                .checkbox(&mut s.keep_index, "Keep the index of the whole computer between runs")
                .on_hover_text("Searching the whole computer works from a list of every file name. With this on, the list is saved when Blitz has read the disks, so the first search after starting answers at once from the saved list while the disks are read again. The file holds names only, never contents. Switching this off deletes it.")
                .changed();
            ui.end_row();

            ui.label("Windows");
            changed |= ui
                .checkbox(&mut s.single_instance, "Keep one window: opening another folder adds a tab")
                .on_hover_text("Takes effect the next time Blitz starts")
                .changed();
            ui.end_row();
        });

        heading(ui, "Sidebar");
        ui.colored_label(pal.dim, "Right-click an entry in the sidebar to remove it, or the title of a section to hide the whole section. Whatever was removed can be brought back here.");
        egui::Grid::new("settings-sidebar").num_columns(2).spacing(vec2(22.0, 10.0)).show(ui, |ui| {
            ui.label("Sections");
            ui.vertical(|ui| {
                for row in SideSection::ALL.chunks(4) {
                    ui.horizontal(|ui| {
                        for &section in row {
                            let mut shown = s.section_shown(section);
                            if ui.checkbox(&mut shown, section.title()).changed() {
                                s.show_section(section, shown);
                                changed = true;
                            }
                        }
                    });
                }
            });
            ui.end_row();

            ui.label("Pinned folders");
            ui.vertical(|ui| {
                // What to do with which pin: move up, move down or remove.
                let mut edit: Option<(PathBuf, Option<bool>)> = None;
                let count = s.pinned.len();
                for (index, folder) in s.pinned.iter().enumerate() {
                    ui.horizontal(|ui| {
                        if ui.add_enabled(index > 0, Button::new("Up").small()).clicked() {
                            edit = Some((folder.clone(), Some(true)));
                        }
                        if ui.add_enabled(index + 1 < count, Button::new("Down").small()).clicked() {
                            edit = Some((folder.clone(), Some(false)));
                        }
                        if ui.small_button("Remove").clicked() {
                            edit = Some((folder.clone(), None));
                        }
                        ui.add(egui::Label::new(folder.to_string_lossy()).truncate());
                    });
                }
                match edit {
                    Some((folder, Some(up))) => actions.push(Action::MovePin(folder, up)),
                    Some((folder, None)) => actions.push(Action::TogglePin(folder)),
                    None => {}
                }
                ui.horizontal(|ui| {
                    let field = TextEdit::singleline(pin_text).id(pin_field_id()).hint_text("Path of a folder to add").desired_width(300.0);
                    pin_enter = ui.add(field).lost_focus() && enter;
                    if (ui.button("Add").clicked() || pin_enter) && !pin_text.trim().is_empty() {
                        actions.push(Action::PinTyped);
                    }
                });
            });
            ui.end_row();

            if !s.side_removed.is_empty() {
                ui.label("Removed entries");
                ui.vertical(|ui| {
                    // The entry to put back; the inner None stands for all of them.
                    let mut restore: Option<Option<PathBuf>> = None;
                    for entry in &s.side_removed {
                        ui.horizontal(|ui| {
                            if ui.small_button("Restore").clicked() {
                                restore = Some(Some(entry.clone()));
                            }
                            let name = if entry.as_os_str().is_empty() { platform::ROOT_LABEL.to_string() } else { entry.to_string_lossy().into_owned() };
                            ui.add(egui::Label::new(name).truncate());
                        });
                    }
                    if s.side_removed.len() > 1 && ui.small_button("Restore all").clicked() {
                        restore = Some(None);
                    }
                    if let Some(which) = restore {
                        s.restore_to_sidebar(which.as_deref());
                        changed = true;
                    }
                });
                ui.end_row();
            }
        });

        heading(ui, "Keyboard shortcuts");
        ui.colored_label(pal.dim, "Change replaces a shortcut, Add gives the command a second one. Copy, cut and paste always stay on Ctrl+C, X and V.");
        egui::Grid::new("settings-keys").num_columns(3).spacing(vec2(16.0, 5.0)).striped(true).show(ui, |ui| {
            for command in Command::ALL {
                ui.label(command.title());
                if capturing == Some(command) {
                    ui.colored_label(pal.accent, "Press the new keys…  (Esc cancels)");
                } else {
                    let keys = s.keys.label(command);
                    ui.colored_label(if keys.is_empty() { pal.faint } else { pal.text }, if keys.is_empty() { "none".to_string() } else { keys });
                }
                ui.horizontal(|ui| {
                    if ui.small_button("Change").clicked() {
                        actions.push(Action::CaptureShortcut(command, false));
                    }
                    if ui.small_button("Add").clicked() {
                        actions.push(Action::CaptureShortcut(command, true));
                    }
                    if ui.small_button("Clear").clicked() {
                        actions.push(Action::ClearShortcut(command));
                    }
                });
                ui.end_row();
            }
        });
        if ui.button("Restore the default shortcuts").clicked() {
            actions.push(Action::ResetShortcuts);
        }

        // Out of the way for everyone who does not use it: nothing else in
        // Blitz brings OneDrive up until it has been set up here.
        heading(ui, "OneDrive (optional)");
        if s.onedrive_account.is_empty() {
            ui.colored_label(pal.dim, "Not set up, and nothing in Blitz needs it. If you use OneDrive, it can be opened as a place in the sidebar, read straight from Microsoft's service, on Windows and Linux alike.");
            if ui.button("Set up OneDrive…").clicked() {
                actions.push(Action::OneDrive);
            }
        } else {
            ui.label(format!("Signed in as {}. OneDrive is a place in the sidebar, under Network.", s.onedrive_account));
            if ui.button("OneDrive account…").on_hover_text("Open OneDrive, or sign out on this computer").clicked() {
                actions.push(Action::OneDrive);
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

        if !drawn_with.is_empty() {
            heading(ui, "Graphics");
            ui.label(format!("The window is drawn with {drawn_with}."));
            ui.colored_label(pal.dim, "Chosen at every start: OpenGL where it works, otherwise the system's other way of drawing. Starting Blitz with --software leaves the graphics card alone.");
        }
    });

    button_row(ui, |ui| {
        if ui.button("Close").clicked() || (enter && capturing.is_none() && !pin_enter && !ui.memory(|m| m.has_focus(start_folder_id()) || m.has_focus(pin_field_id()))) {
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

/// What the controls of the preview pane ask for; carried out once the pane is drawn.
enum PreviewAsk {
    /// Turn to this page; `true` shows its end first.
    Turn(usize, bool),
    FindChanged,
    /// To the next match (true) or the previous one.
    FindStep(bool),
}

/// The search box of the preview pane with its two arrows. Enter goes to the
/// next match and Shift+Enter to the previous one.
fn preview_find(ui: &mut Ui, pal: &Pal, preview: &mut Preview, hint: &str, asks: &mut Vec<PreviewAsk>) {
    // From the right: the two arrows, then the box takes exactly what is left.
    // (A row even slightly wider than the pane would make the pane grow by itself.)
    ui.allocate_ui_with_layout(vec2(ui.available_width(), 28.0), egui::Layout::right_to_left(Align::Center), |ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        let searching = !preview.find.applied().is_empty();
        if icon_button(ui, pal, Glyph::Forward, searching, "Next match (Enter)") {
            asks.push(PreviewAsk::FindStep(true));
        }
        if icon_button(ui, pal, Glyph::Back, searching, "Previous match (Shift+Enter)") {
            asks.push(PreviewAsk::FindStep(false));
        }
        let field = TextEdit::singleline(&mut preview.find.query).id(preview_find_id()).hint_text(hint).desired_width(f32::INFINITY);
        let resp = ui.add(field);
        if resp.changed() {
            asks.push(PreviewAsk::FindChanged);
        }
        let (enter, shift) = ui.input(|i| (i.key_pressed(Key::Enter), i.modifiers.shift));
        if resp.lost_focus() && enter {
            asks.push(PreviewAsk::FindStep(!shift));
            // Stay in the box, so that Enter again goes on to the next one.
            resp.request_focus();
        }
    });
}

fn preview_pane(app: &mut App, ui: &mut Ui, pal: &Pal) {
    let ctx = ui.ctx().clone();
    let edge = ui.max_rect();
    ui.painter().vline(edge.left() + 0.5, edge.y_range(), Stroke::new(1.0, pal.border));

    let tab = &app.tabs[app.active];
    let chosen = tab.single_selected();
    // A cloud file that is not downloaded is described, never opened (that would fetch it).
    let subject = chosen.filter(|&vi| tab.entry(vi).flags & fsx::F_ONLINE == 0).map(|vi| {
        let e = tab.entry(vi);
        Subject { path: tab.entry_path(vi), modified: e.modified, size: e.size, is_dir: e.is_dir(), kind: fsx::kind_of(e) }
    });
    app.preview.show(subject, &ctx);
    // The content is lent to the drawing code below, so that the controls can
    // change the rest of the preview (the search box, the page box) meanwhile.
    let content = std::mem::replace(&mut app.preview.content, Content::Plain);
    let preview = &mut app.preview;
    let mut asks: Vec<PreviewAsk> = Vec::new();
    let dimmer = pal.faint.lerp_to_gamma(pal.dim, 0.5);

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
                ui.colored_label(dimmer, "Select a file to preview it.");
            }
            return;
        };
        let e = tab.entry(vi);
        let width = ui.available_width();
        let tall = (ui.available_height() * 0.62).max(120.0);

        match &content {
            Content::Picture(texture) => {
                let size = texture.size_vec2();
                let scale = (width / size.x).min(tall / size.y).min(1.0);
                let (slot, _) = ui.allocate_exact_size(vec2(width, (size.y * scale).max(40.0)), Sense::hover());
                let image = Rect::from_center_size(slot.center(), size * scale);
                ui.painter().image(texture.id(), image, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
                ui.painter().rect_stroke(image, 0.0, Stroke::new(1.0, pal.border), StrokeKind::Outside);
            }
            Content::Page { texture, pages, .. } => {
                let pages = *pages;
                let wanted = preview.page();
                if pages > 1 {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 2.0;
                        if icon_button(ui, pal, Glyph::Back, wanted > 0, "Previous page (Left)") {
                            asks.push(PreviewAsk::Turn(wanted.saturating_sub(1), false));
                        }
                        if icon_button(ui, pal, Glyph::Forward, wanted + 1 < pages, "Next page (Right)") {
                            asks.push(PreviewAsk::Turn(wanted + 1, false));
                        }
                        ui.add_space(6.0);
                        ui.colored_label(pal.dim, "Page");
                        ui.add_space(4.0);
                        // The box follows the page on screen unless a number is being typed into it.
                        if !ui.memory(|m| m.has_focus(preview_page_id())) {
                            preview.page_text = (wanted + 1).to_string();
                        }
                        let field = TextEdit::singleline(&mut preview.page_text).id(preview_page_id()).desired_width(40.0).horizontal_align(Align::Center);
                        let resp = ui.add(field).on_hover_text("Type a page number and press Enter");
                        if resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                            if let Ok(number) = preview.page_text.trim().parse::<usize>() {
                                asks.push(PreviewAsk::Turn(number.clamp(1, pages) - 1, false));
                            }
                        }
                        ui.add_space(4.0);
                        ui.colored_label(pal.dim, format!("of {}", fsx::fmt_count(pages as u64)));
                    });
                }
                preview_find(ui, pal, preview, "Find in this document", &mut asks);
                if !preview.find.applied().is_empty() {
                    let found = preview.find.page_hits.len();
                    let note = match preview.find.note() {
                        FindNote::Reading(so_far) => format!("Reading the text…  {} pages so far", fsx::fmt_count(so_far as u64)),
                        FindNote::Unreadable => "The text of this file cannot be read.".to_string(),
                        FindNote::NoText => "These pages hold no text to search (a scan?).".to_string(),
                        FindNote::NotFound => "Not found.".to_string(),
                        FindNote::Found => match preview.find.page_hits.iter().position(|(page, _)| *page == wanted) {
                            Some(at) => format!("Page {} of the {} that have it", at + 1, fsx::fmt_count(found as u64)),
                            None => format!("On {} page{}  ·  Enter goes to the next", fsx::fmt_count(found as u64), if found == 1 { "" } else { "s" }),
                        },
                    };
                    ui.colored_label(pal.dim, note);
                    if let Some((excerpt, count)) = preview.find.excerpt(wanted) {
                        let times = if count > 1 { format!("{count}× on this page:  ") } else { String::new() };
                        ui.add(egui::Label::new(egui::RichText::new(format!("{times}{excerpt}")).size(12.0).color(pal.text)).wrap());
                    }
                }

                // The page as wide as the pane; a tall one scrolls.
                let room = (ui.available_height() - 150.0).max(160.0);
                let size = texture.size_vec2();
                // The scroll bar lies over the page's margin: if it took room of its own,
                // the page would change size whenever the bar comes or goes.
                ui.spacing_mut().scroll.floating = true;
                ui.spacing_mut().scroll.floating_allocated_width = 0.0;
                let mut area = ScrollArea::vertical().id_salt("preview-page").max_height(room).auto_shrink([false, true]);
                if let Some(to) = preview.scroll_to.take() {
                    area = area.vertical_scroll_offset(to);
                }
                let out = area.show(ui, |ui| {
                    let shown = size * (ui.available_width() / size.x.max(1.0));
                    let (slot, _) = ui.allocate_exact_size(shown, Sense::hover());
                    ui.painter().image(texture.id(), slot, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
                    ui.painter().rect_stroke(slot, 0.0, Stroke::new(1.0, pal.border), StrokeKind::Inside);
                });
                // The wheel scrolls the page, and at its end goes on to the next one.
                let wheel = ui.input(|i| i.raw_scroll_delta.y);
                if wheel != 0.0 && ui.rect_contains_pointer(out.inner_rect) {
                    let lowest = (out.content_size.y - out.inner_rect.height()).max(0.0);
                    if wheel < 0.0 && preview.page_scroll >= lowest - 1.0 && wanted + 1 < pages {
                        asks.push(PreviewAsk::Turn(wanted + 1, false));
                    } else if wheel > 0.0 && preview.page_scroll <= 1.0 && wanted > 0 {
                        asks.push(PreviewAsk::Turn(wanted - 1, true));
                    }
                }
                preview.page_scroll = out.state.offset.y;
            }
            Content::Text { text, truncated } => {
                preview_find(ui, pal, preview, "Find in this file", &mut asks);
                let hits = &preview.find.text_hits;
                if !preview.find.applied().is_empty() {
                    let note = if hits.is_empty() { "Not found.".to_string() } else { format!("{} of {}", preview.find.current + 1, fsx::fmt_count(hits.len() as u64)) };
                    ui.colored_label(pal.dim, note);
                }
                let room = (ui.available_height() - 170.0).max(120.0);
                let reveal = std::mem::take(&mut preview.find.reveal);
                Frame::new().fill(pal.field).stroke(Stroke::new(1.0, pal.border)).corner_radius(6.0).inner_margin(Margin::same(8)).show(ui, |ui| {
                    ScrollArea::vertical().id_salt("preview-text").max_height(room).auto_shrink([false, true]).show(ui, |ui| {
                        // The text with every match marked, and the current one marked stronger.
                        let plain = egui::TextFormat { font_id: FontId::monospace(12.0), color: pal.text, ..Default::default() };
                        let mut job = LayoutJob::default();
                        job.wrap.max_width = ui.available_width();
                        let mut at = 0;
                        for (index, hit) in hits.iter().enumerate() {
                            job.append(&text[at..hit.start], 0.0, plain.clone());
                            let current = index == preview.find.current;
                            let marked = egui::TextFormat {
                                background: if current { pal.accent } else { pal.sel },
                                color: if current { Color32::WHITE } else { pal.text },
                                ..plain.clone()
                            };
                            job.append(&text[hit.clone()], 0.0, marked);
                            at = hit.end;
                        }
                        job.append(&text[at..], 0.0, plain);
                        let galley = ui.painter().layout_job(job);
                        let (slot, _) = ui.allocate_exact_size(galley.size(), Sense::hover());
                        if reveal {
                            if let Some(hit) = hits.get(preview.find.current) {
                                let cursor = CCursor::new(text[..hit.start].chars().count());
                                let spot = galley.pos_from_cursor(cursor).translate(slot.min.to_vec2());
                                ui.scroll_to_rect(spot.expand2(vec2(0.0, 40.0)), Some(Align::Center));
                            }
                        }
                        ui.painter().galley(slot.min, galley, pal.text);
                    });
                });
                if *truncated {
                    ui.colored_label(dimmer, "Showing the beginning of the file; the search covers that part.");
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

    app.preview.content = content;
    for ask in asks {
        match ask {
            PreviewAsk::Turn(page, from_below) => app.preview.turn_to(page, from_below, &ctx),
            PreviewAsk::FindChanged => app.preview.find_changed(&ctx),
            PreviewAsk::FindStep(forward) => app.preview.find_step(forward, &ctx),
        }
    }
}

// ---------------------------------------------------------------------------
// Panes, the size map and the transfer window
// ---------------------------------------------------------------------------

/// The middle of the window: one listing, or two side by side.
fn central(app: &mut App, ui: &mut Ui, pal: &Pal, actions: &mut Vec<Action>) {
    let full = ui.available_rect_before_wrap();
    match app.other_pane() {
        None => pane(app, ui, pal, actions, app.active, full, false),
        Some(other) => {
            let active_on_right = app.pane.as_ref().is_some_and(|p| p.active_on_right);
            let mid = full.center().x.round();
            let left = Rect::from_min_max(full.min, pos2(mid - 0.5, full.bottom()));
            let right = Rect::from_min_max(pos2(mid + 0.5, full.top()), full.max);
            let (left_tab, right_tab) = if active_on_right { (other, app.active) } else { (app.active, other) };
            pane(app, ui, pal, actions, left_tab, left, true);
            pane(app, ui, pal, actions, right_tab, right, true);
            ui.painter().vline(mid, full.y_range(), Stroke::new(1.0, pal.border));
        }
    }
}

/// One pane: an optional caption naming its folder, then the listing or the size map.
fn pane(app: &mut App, ui: &mut Ui, pal: &Pal, actions: &mut Vec<Action>, ti: usize, rect: Rect, captioned: bool) {
    let is_active = ti == app.active;
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect).id_salt(("pane", app.tabs[ti].id)));
    child.set_clip_rect(rect);
    child.spacing_mut().item_spacing = Vec2::ZERO;

    if captioned {
        let (strip, resp) = child.allocate_exact_size(vec2(rect.width(), 24.0), Sense::click());
        let p = child.painter().clone();
        p.rect_filled(strip, 0.0, if is_active { pal.panel } else { pal.chrome });
        let tab = &app.tabs[ti];
        icons::folder_icon(&p, icons::centered(Rect::from_min_size(pos2(strip.left() + 8.0, strip.top()), vec2(18.0, 24.0)), 13.0));
        let title_r = Rect::from_min_max(pos2(strip.left() + 30.0, strip.top()), pos2(strip.right() - 8.0, strip.bottom()));
        let used = text_in(&p, title_r, &tab.title(), FontId::proportional(12.5), if is_active { pal.text } else { pal.dim }, false);
        let path_r = Rect::from_min_max(pos2(title_r.left() + used + 10.0, strip.top()), title_r.max);
        if path_r.width() > 60.0 {
            text_in(&p, path_r, &platform::path_text(&tab.path), FontId::proportional(11.5), pal.faint.lerp_to_gamma(pal.dim, 0.4), false);
        }
        if is_active {
            p.hline(strip.x_range(), strip.bottom() - 1.0, Stroke::new(2.0, pal.accent));
        }
        if resp.clicked() && !is_active {
            actions.push(Action::FocusPane(ti));
        }
    }

    // Files dragged over the pane (not onto a folder in it) land in its folder.
    let here = app.tabs[ti].path.clone();
    if app.tabs[ti].search.is_none() {
        drop_zone(&mut app.drag, &child, rect, &here);
    }
    if app.settings.view == ViewMode::Map {
        size_map(app, &mut child, pal, actions, ti);
    } else {
        file_list(app, &mut child, pal, actions, ti);
    }
    if app.drag.as_ref().is_some_and(|d| d.target.as_deref() == Some(here.as_path())) {
        ui.painter().rect_stroke(rect.shrink(1.0), 4.0, Stroke::new(2.0, pal.accent), StrokeKind::Inside);
    }
}

fn menu_info(app: &App) -> MenuInfo {
    MenuInfo {
        can_paste: app.can_paste(),
        show_hidden: app.settings.show_hidden,
        undo: app.undo_label(),
        redo: app.redo_label(),
        view: app.settings.view,
        pinned: app.settings.pinned.clone(),
        two_panes: app.pane.is_some(),
        folder_sizes: false,
    }
}

/// Splits `area` into rectangles whose areas are proportional to `sizes`
/// (largest first), keeping them as close to square as possible: the
/// "squarified treemap" layout.
fn squarify(sizes: &[f64], area: Rect) -> Vec<Rect> {
    let total: f64 = sizes.iter().sum();
    let mut out = Vec::with_capacity(sizes.len());
    if total <= 0.0 || area.width() <= 0.0 || area.height() <= 0.0 {
        return out;
    }
    let scale = (area.width() as f64 * area.height() as f64) / total;
    let mut free = area;
    let mut i = 0;
    while i < sizes.len() {
        let short = free.width().min(free.height()) as f64;
        if short <= 0.5 {
            break;
        }
        // Add items to the current strip while its worst aspect ratio improves.
        let largest = sizes[i] * scale;
        let (mut strip, mut j, mut best) = (0.0, i, f64::MAX);
        while j < sizes.len() {
            let s = sizes[j] * scale;
            let sum = strip + s;
            let worst = (short * short * largest / (sum * sum)).max(sum * sum / (short * short * s));
            if worst > best {
                break;
            }
            best = worst;
            strip = sum;
            j += 1;
        }
        let thickness = (strip / short) as f32;
        let along_left = free.width() >= free.height();
        let mut at = if along_left { free.top() } else { free.left() };
        for size in &sizes[i..j] {
            let length = (size * scale / thickness as f64) as f32;
            out.push(if along_left {
                Rect::from_min_size(pos2(free.left(), at), vec2(thickness, length))
            } else {
                Rect::from_min_size(pos2(at, free.top()), vec2(length, thickness))
            });
            at += length;
        }
        if along_left {
            free.min.x += thickness;
        } else {
            free.min.y += thickness;
        }
        i = j;
    }
    out
}

/// The size map: every item in the folder as a tile whose area is the space it takes.
fn size_map(app: &mut App, ui: &mut Ui, pal: &Pal, actions: &mut Vec<Action>, ti: usize) {
    let ctx = ui.ctx().clone();
    let is_active = ti == app.active;
    let first_action = actions.len();
    let menu = menu_info(app);
    let area = ui.available_rect_before_wrap();
    let resp = ui.allocate_rect(area, Sense::click());
    let p = ui.painter().clone();
    let tab = &mut app.tabs[ti];
    let dir_sizes = &mut app.dir_sizes;

    // Sizes: files know theirs, folders are measured in the background.
    let mut waiting = 0usize;
    let mut items: Vec<(usize, u64)> = Vec::with_capacity(tab.view.len());
    let mut sized: Vec<(usize, u64)> = Vec::new();
    for (vi, &ei) in tab.view.iter().enumerate() {
        let e = &tab.entries[ei as usize];
        let size = if e.is_dir() && e.flags & (fsx::F_SIZED | fsx::F_DRIVE) == 0 && tab.search.is_none() {
            match dir_sizes.get(&fsx::entry_path(&tab.path, e), e.modified, &ctx) {
                Some(size) => {
                    sized.push((ei as usize, size));
                    size
                }
                None => {
                    waiting += 1;
                    0
                }
            }
        } else {
            e.size
        };
        if size > 0 {
            items.push((vi, size));
        }
    }
    for (index, size) in sized {
        let e = &mut tab.entries[index];
        e.size = size;
        e.flags |= fsx::F_SIZED;
    }
    items.sort_unstable_by(|a, b| b.1.cmp(&a.1));
    items.truncate(400);
    let total: u64 = items.iter().map(|i| i.1).sum();

    let footer = Rect::from_min_max(pos2(area.left(), area.bottom() - 22.0), area.max);
    let canvas = Rect::from_min_max(area.min + vec2(6.0, 6.0), pos2(area.right() - 6.0, footer.top()));
    if items.is_empty() {
        let message = if waiting > 0 || tab.loading { "Measuring…" } else { "Nothing here takes up any space" };
        p.text(canvas.center(), Align2::CENTER_CENTER, message, FontId::proportional(14.0), pal.dim);
    }
    let sizes: Vec<f64> = items.iter().map(|i| i.1 as f64).collect();
    let tiles = squarify(&sizes, canvas);
    let pointer = resp.hover_pos();
    let mut hovered = None;
    for (k, tile) in tiles.iter().enumerate() {
        let (vi, size) = items[k];
        let e = tab.entry(vi);
        let inner = tile.shrink(1.0);
        if inner.width() < 1.0 || inner.height() < 1.0 {
            continue;
        }
        let base = icons::kind_color(fsx::kind_of(e), pal.dark);
        let hot = pointer.is_some_and(|pos| tile.contains(pos));
        if hot {
            hovered = Some(k);
        }
        let fill = pal.bg.lerp_to_gamma(base, if hot { 0.62 } else { 0.42 });
        p.rect_filled(inner, 3.0, fill);
        if e.selected {
            p.rect_stroke(inner, 3.0, Stroke::new(2.0, pal.accent), StrokeKind::Inside);
        }
        if inner.width() > 54.0 && inner.height() > 20.0 {
            let clip = p.with_clip_rect(inner);
            let name_r = Rect::from_min_max(inner.min + vec2(6.0, 4.0), pos2(inner.right() - 6.0, inner.top() + 20.0));
            text_in(&clip, name_r, e.fname(), FontId::proportional(12.5), pal.text, false);
            if inner.height() > 38.0 {
                let size_r = Rect::from_min_max(pos2(name_r.left(), name_r.bottom()), pos2(name_r.right(), name_r.bottom() + 16.0));
                let share = if total > 0 { size as f64 / total as f64 * 100.0 } else { 0.0 };
                text_in(&clip, size_r, &format!("{}  ·  {share:.0}%", fsx::fmt_size(size)), FontId::proportional(11.5), pal.dim, false);
            }
        }
    }

    // Mouse: click selects, double-click opens, right-click gives the usual menu.
    let under = |pos: Pos2| tiles.iter().position(|t| t.contains(pos)).map(|k| items[k].0);
    let touched = resp.clicked() || resp.secondary_clicked();
    if resp.clicked() {
        match resp.interact_pointer_pos().and_then(under) {
            Some(vi) if ui.input(|i| i.modifiers.command) => tab.toggle(vi),
            Some(vi) => tab.select_only(vi),
            None => tab.clear_selection(),
        }
    }
    if resp.double_clicked() {
        if let Some(vi) = resp.interact_pointer_pos().and_then(under) {
            actions.push(Action::OpenRow(vi));
        }
    }
    if resp.secondary_clicked() {
        match resp.interact_pointer_pos().and_then(under) {
            Some(vi) if !tab.entry(vi).selected => tab.select_only(vi),
            Some(_) => {}
            None => tab.clear_selection(),
        }
    }
    resp.context_menu(|ui| context_menu(ui, tab, &menu, actions));
    if let Some(k) = hovered {
        let (vi, size) = items[k];
        let e = tab.entry(vi);
        resp.on_hover_text_at_pointer(format!("{}\n{}  ({} bytes)", e.fname(), fsx::fmt_size(size), fsx::fmt_count(size)));
    }

    let note = if waiting > 0 {
        format!("Measuring {} folder{}…  {} so far", fsx::fmt_count(waiting as u64), if waiting == 1 { "" } else { "s" }, fsx::fmt_size(total))
    } else {
        format!("{} in this folder", fsx::fmt_size(total))
    };
    p.text(pos2(footer.left() + 10.0, footer.center().y), Align2::LEFT_CENTER, note, FontId::proportional(12.0), pal.dim);
    if touched && !is_active {
        actions.insert(first_action, Action::FocusPane(ti));
    }
}

/// A small floating window listing the running file operations, with speed,
/// time left, and pause / cancel for each.
fn transfers(app: &mut App, ctx: &Context, pal: &Pal, actions: &mut Vec<Action>) {
    if !app.show_transfers || app.ops.is_empty() {
        return;
    }
    let frame = Frame::popup(&ctx.style()).inner_margin(Margin::same(14));
    egui::Window::new("Transfers")
        .id(egui::Id::new("blitz-transfers"))
        .title_bar(false)
        .resizable(false)
        .collapsible(false)
        .frame(frame)
        .anchor(Align2::RIGHT_BOTTOM, vec2(-14.0, -40.0))
        .show(ctx, |ui| {
            ui.set_width(400.0);
            ui.spacing_mut().item_spacing.y = 6.0;
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("Transfers").size(15.0));
                ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                    if ui.small_button("Hide").clicked() {
                        actions.push(Action::ToggleTransfers);
                    }
                });
            });
            for (index, job) in app.ops.iter().enumerate() {
                let progress = &job.run.progress;
                let done = progress.done_bytes.load(Ordering::Relaxed);
                let total = progress.total_bytes.load(Ordering::Relaxed);
                let items = progress.done_items.load(Ordering::Relaxed);
                let paused = progress.paused.load(Ordering::Relaxed);
                ui.separator();
                ui.label(format!("{} {}", job.run.title, job.detail));
                let fraction = if total > 0 { (done as f32 / total as f32).clamp(0.0, 1.0) } else { 0.0 };
                let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), 6.0), Sense::hover());
                ui.painter().rect_filled(bar, 3.0, pal.hover);
                if total > 0 {
                    let filled = Rect::from_min_max(bar.min, pos2(bar.left() + bar.width() * fraction, bar.bottom()));
                    ui.painter().rect_filled(filled, 3.0, if paused { pal.dim } else { pal.accent });
                }
                let mut line = if total > 0 {
                    format!("{} of {}", fsx::fmt_size(done), fsx::fmt_size(total))
                } else {
                    format!("{} done", fsx::fmt_count(items))
                };
                if paused {
                    line.push_str("  ·  paused");
                } else if job.speed > 1.0 && total > done {
                    let left = ((total - done) as f64 / job.speed).ceil() as u64;
                    let eta = if left >= 3600 {
                        format!("{} h {} min", left / 3600, (left % 3600) / 60)
                    } else if left >= 60 {
                        format!("{} min {} s", left / 60, left % 60)
                    } else {
                        format!("{left} s")
                    };
                    line.push_str(&format!("  ·  {}/s  ·  about {eta} left", fsx::fmt_size(job.speed as u64)));
                }
                ui.colored_label(pal.dim, line);
                ui.horizontal(|ui| {
                    if ui.small_button(if paused { "Resume" } else { "Pause" }).clicked() {
                        actions.push(Action::PauseOp(job.id()));
                    }
                    if ui.small_button("Cancel").clicked() {
                        actions.push(Action::CancelOp(index));
                    }
                });
            }
        });
    ctx.request_repaint_after(std::time::Duration::from_millis(200));
}
