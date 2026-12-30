//! Rendering.

use std::{
    hash::{Hash, Hasher},
    ops::Range,
    time::Duration,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use gpui::{
    Animation, AnimationExt, SpringAnimation, SpringConfig, ease_out_quint, pulsating_between,
    AnyElement, AnyView, App, deferred, rgba, canvas, ClickEvent, Context, Div, ExternalDragPayload, ExternalPaths, FileDragPaths, IntoElement,
    Rgba,
    DragMoveEvent, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, NavigationDirection, ObjectFit, Point, Render,
    ScrollEvent, SharedString, Stateful, Window, div, img, prelude::*, px, relative, rgb, uniform_list,
};

use crate::app::{FilesApp, plural};
use crate::dbg_log;
use crate::extras::MenuKey;
use crate::fsops::{self, Entry, SortKey};
use crate::menu::icon_named;
use crate::model::*;
use crate::textedit::TextBuf;
use crate::theme::{Theme, mix, on_accent, wash};
use crate::*;

const TREE_W: f32 = 230.0;
const PREVIEW_W: f32 = 300.0;
const COL_W: f32 = 240.0;

// ----------------------------------------------------------------------------------------------
// Small building blocks
// ----------------------------------------------------------------------------------------------

fn text_prefix_width(window: &Window, text: &str, chars: usize) -> f32 {
    let prefix: String = text.chars().take(chars).collect();
    if prefix.is_empty() {
        return 0.0;
    }
    let style = window.text_style();
    let run = gpui::TextRun {
        len: prefix.len(),
        font: style.font(),
        color: style.color,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let layout = window.text_system().layout_line(&prefix, style.font_size.to_pixels(window.rem_size()), &[run], None);
    f32::from(layout.width)
}

fn caret_at_x(window: &Window, text: &str, x: f32) -> usize {
    if text.is_empty() || x <= 0.0 {
        return 0;
    }
    let style = window.text_style();
    let run = gpui::TextRun {
        len: text.len(),
        font: style.font(),
        color: style.color,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let layout = window.text_system().layout_line(text, style.font_size.to_pixels(window.rem_size()), &[run], None);
    let mut byte = layout.index_for_x(px(x)).unwrap_or(text.len()).min(text.len());
    while byte > 0 && !text.is_char_boundary(byte) {
        byte -= 1;
    }
    text[..byte].chars().count()
}

static EDIT_FIELD: Mutex<Option<(f32, f32)>> = Mutex::new(None);

/// Shared single-line field: click to place the caret, drag to select, double-click a word.
pub(crate) fn text_field(buf: &TextBuf, t: &Theme, scroll: f32, cx: &mut Context<FilesApp>) -> impl IntoElement {
    let (before, sel, after) = buf.parts();

    let mut d = div().flex().flex_row().items_center().whitespace_nowrap().ml(px(-scroll)).child(before);
    if buf.has_selection() {
        d = d.child(div().bg(rgb(t.accent)).text_color(rgb(0x101010)).child(sel));
    } else {
        d = d.child(div().w(px(1.5)).h(px(16.)).flex_none().bg(rgb(t.text)));
    }
    div()
        .id("text-field")
        .w_full()
        .overflow_hidden()
        .cursor_text()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                let left = EDIT_FIELD.lock().ok().and_then(|g| *g).map(|(l, _)| l).unwrap_or(f32::from(ev.position.x));
                let x = f32::from(ev.position.x) - left + this.edit_scroll;
                let caret = caret_at_x(window, &this.edit_buf.text, x);
                if ev.click_count >= 3 {
                    this.edit_buf.select_all();
                    this.edit_drag = false;
                } else if ev.click_count == 2 {
                    this.edit_buf.select_word_at(caret);
                    this.edit_drag = false;
                } else {
                    this.edit_buf.set_caret(caret, ev.modifiers.shift);
                    this.edit_drag = true;
                }
                cx.stop_propagation();
                cx.notify();
            }),
        )
        .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, window, cx| {
            if this.edit_drag && this.edit.is_some() {
                let left = EDIT_FIELD.lock().ok().and_then(|g| *g).map(|(l, _)| l).unwrap_or(f32::from(ev.position.x));
                let x = f32::from(ev.position.x) - left + this.edit_scroll;
                let caret = caret_at_x(window, &this.edit_buf.text, x);
                this.edit_buf.set_caret(caret, true);
                cx.notify();
            }
        }))
        .child(
            canvas(
                |_, _, _| (),
                |bounds, _, _, _| {
                    if let Ok(mut field) = EDIT_FIELD.lock() {
                        *field = Some((f32::from(bounds.origin.x), f32::from(bounds.size.width)));
                    }
                },
            )
            .absolute()
            .size_full(),
        )
        .child(d.child(after))
}

fn raster_icon(icon: &Option<Arc<Path>>, size: f32, t: &Theme) -> Option<PathBuf> {
    let p = icon.as_ref()?;
    let svg_file = p.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("svg"));
    let tint = (svg_file && fsops::svg_is_monochrome(p)).then_some(t.text);
    Some(fsops::display_icon(p, fsops::icon_raster_px(size), tint))
}

fn icon_img(path: PathBuf, size: f32) -> AnyElement {
    img(path).w(px(size)).h(px(size)).flex_none().object_fit(ObjectFit::Contain).into_any_element()
}

fn icon_el(icon: &Option<Arc<Path>>, is_dir: bool, size: f32, t: &Theme) -> AnyElement {
    match raster_icon(icon, size, t) {
        Some(shown) => icon_img(shown, size),
        None => div()
            .w(px(size * 0.8))
            .h(px(size * 0.65))
            .flex_none()
            .rounded_sm()
            .bg(rgb(if is_dir { 0xf0c24b } else { mix(t.dim, t.bg, 0.2) }))
            .into_any_element(),
    }
}

/// Thumbnail when available (and enabled), otherwise the theme icon.
fn entry_visual(e: &Entry, size: f32, thumbs: bool, t: &Theme) -> AnyElement {
    if thumbs {
        if let Some(th) = &e.thumb {
            if e.is_dir {
                return folder_preview_el(e, size, t);
            }
            return img(th.clone())
                .w(px(size))
                .h(px(size))
                .flex_none()
                .object_fit(ObjectFit::Contain)
                .into_any_element();
        }
    }
    icon_el(&e.icon, e.is_dir, size, t)
}

fn preview_photo(path: &Arc<Path>, left: f32, top: f32, w: f32, h: f32, framed: bool) -> AnyElement {
    let shown = fsops::display_bitmap(path, fsops::icon_raster_px(w), fsops::icon_raster_px(h));
    let mut photo = img(shown)
        .absolute()
        .left(px(left))
        .top(px(top))
        .w(px(w))
        .h(px(h))
        .rounded_sm()
        .object_fit(ObjectFit::Cover);
    if framed {
        photo = photo.border_1().border_color(rgb(0xf4f4f4));
    }
    photo.into_any_element()
}

/// Interior of the Fluent folder body, inset from the outline. Fractions of the icon square.
const FOLDER_BODY_LEFT: f32 = 0.20;
const FOLDER_BODY_TOP: f32 = 0.36;
const FOLDER_BODY_RIGHT: f32 = 0.795;
const FOLDER_BODY_BOTTOM: f32 = 0.735;

#[derive(Clone, Copy, Debug)]
struct PreviewSlot {
    left: f32,
    top: f32,
    w: f32,
    h: f32,
}

/// One cover, two side-by-side pictures, or a 2×2 grid, all inside the folder body.
fn folder_preview_slots(count: usize, size: f32) -> Vec<PreviewSlot> {
    let left = size * FOLDER_BODY_LEFT;
    let top = size * FOLDER_BODY_TOP;
    let body_w = size * (FOLDER_BODY_RIGHT - FOLDER_BODY_LEFT);
    let body_h = size * (FOLDER_BODY_BOTTOM - FOLDER_BODY_TOP);
    let gap = size * 0.02;
    match count {
        0 => Vec::new(),
        1 => vec![PreviewSlot { left, top, w: body_w, h: body_h }],
        2 => {
            let cell_w = (body_w - gap) * 0.5;
            vec![
                PreviewSlot { left, top, w: cell_w, h: body_h },
                PreviewSlot { left: left + cell_w + gap, top, w: cell_w, h: body_h },
            ]
        }
        n => {
            let cell_w = (body_w - gap) * 0.5;
            let cell_h = (body_h - gap) * 0.5;
            let mut slots = vec![
                PreviewSlot { left, top, w: cell_w, h: cell_h },
                PreviewSlot { left: left + cell_w + gap, top, w: cell_w, h: cell_h },
                PreviewSlot { left, top: top + cell_h + gap, w: cell_w, h: cell_h },
                PreviewSlot { left: left + cell_w + gap, top: top + cell_h + gap, w: cell_w, h: cell_h },
            ];
            slots.truncate(n.min(4));
            slots
        }
    }
}

/// Dolphin-style folder previews: one large cover, or a grid of the pictures inside.
fn folder_preview_el(e: &Entry, size: f32, t: &Theme) -> AnyElement {
    let photos: Vec<Arc<Path>> = if e.folder_previews.is_empty() {
        e.thumb.iter().cloned().collect()
    } else {
        e.folder_previews.clone()
    };
    let framed = size >= 40.0;
    let shown = raster_icon(&e.icon, size, t);
    let hollow = shown.as_ref().is_some_and(|p| fsops::icon_body_is_hollow(p));
    let icon = match shown {
        Some(path) => icon_img(path, size),
        None => icon_el(&e.icon, true, size, t),
    };
    let mut stack = div().relative().w(px(size)).h(px(size)).flex_none();
    if hollow {
        for (photo, slot) in photos.iter().zip(folder_preview_slots(photos.len(), size)) {
            stack = stack.child(preview_photo(photo, slot.left, slot.top, slot.w, slot.h, framed));
        }
        stack = stack.child(icon);
    } else {
        stack = stack.child(icon);
        for (photo, slot) in photos.iter().zip(folder_preview_slots(photos.len(), size)) {
            stack = stack.child(preview_photo(photo, slot.left, slot.top, slot.w, slot.h, framed));
        }
    }
    stack.overflow_hidden().into_any_element()
}

fn fill(color: u32, alpha: f32) -> Rgba {
    wash(color, alpha)
}

/// Hover and selection stay a little stronger than the surface so they remain visible on glass.
fn lift(alpha: f32) -> f32 {
    (alpha + 0.16).min(1.0)
}

fn tag_dots(tags: &[SharedString]) -> Div {
    let mut d = div().flex().flex_row().gap_1().items_center().flex_none();
    for tag in tags {
        d = d.child(div().w(px(9.)).h(px(9.)).rounded_full().bg(rgb(fsops::tag_color(tag))));
    }
    d
}

/// Toolbar-style button: theme icon with a text fallback.
fn icon_button(t: Theme, alpha: f32, id: &'static str, icon: &str, fallback: &'static str, enabled: bool) -> Stateful<Div> {
    let inner = icon_named(icon, 22., t.text).unwrap_or_else(|| div().text_sm().child(fallback).into_any_element());
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .flex_none()
        .w(px(34.))
        .h(px(34.))
        .rounded_lg()
        .when(!enabled, |d| d.opacity(0.35))
        .when(enabled, |d| d.cursor_pointer().hover(|s| s.bg(fill(t.hover, lift(alpha)))))
        .tooltip(tip(fallback))
        .child(inner)
}

fn cmd_button(t: Theme, alpha: f32, id: &'static str, icon: &str, label: &'static str, enabled: bool, active: bool) -> Stateful<Div> {
    let mut d = div()
        .id(id)
        .flex()
        .flex_row()
        .items_center()
        .gap_1p5()
        .flex_none()
        .h(px(32.))
        .px_2p5()
        .rounded_lg()
        .when(!enabled, |d| d.opacity(0.38))
        .when(active, |d| d.bg(fill(t.selected, lift(alpha))))
        .when(enabled && !active, |d| d.cursor_pointer().hover(|s| s.bg(fill(t.hover, lift(alpha)))))
        .when(enabled && active, |d| d.cursor_pointer());
    if let Some(i) = icon_named(icon, 20., t.text) {
        d = d.child(i);
    }
    d.child(label)
}

struct Tip(SharedString);

impl Render for Tip {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .rounded_md()
            .bg(rgb(0x2a2a2a))
            .border_1()
            .border_color(rgb(0x4a4a4a))
            .text_sm()
            .text_color(rgb(0xf2f2f2))
            .child(self.0.clone())
    }
}

fn tip(label: &'static str) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    tip_text(label)
}

fn tip_text(label: impl Into<SharedString>) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let label = label.into();
    move |_, cx| cx.new(|_| Tip(label.clone())).into()
}

fn icon_cmd(t: Theme, alpha: f32, id: &'static str, icon: &str, fallback: &'static str, enabled: bool, active: bool) -> Stateful<Div> {
    let icon_el = icon_named(icon, 22., t.text).or_else(|| {
        (icon == "edit-rename").then(|| icon_named("document-edit", 22., t.text)).flatten()
    });
    let inner = icon_el.unwrap_or_else(|| div().text_xs().child(fallback.chars().next().unwrap_or('•').to_string()).into_any_element());
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .flex_none()
        .w(px(34.))
        .h(px(34.))
        .rounded_lg()
        .tooltip(tip(fallback))
        .when(!enabled, |d| d.opacity(0.38))
        .when(active, |d| d.bg(fill(t.selected, lift(alpha))))
        .when(enabled && !active, |d| d.cursor_pointer().hover(|s| s.bg(fill(t.hover, lift(alpha)))))
        .when(enabled && active, |d| d.cursor_pointer())
        .child(inner)
}

fn tool_cluster(t: Theme, alpha: f32) -> Div {
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap_0p5()
        .p_0p5()
        .rounded_xl()
        .bg(fill(t.surface, alpha))
        .border_1()
        .border_color(fill(t.border, alpha))
}

fn scope_chip(t: Theme, id: &'static str, label: &'static str, on: bool, cx: &mut Context<FilesApp>, everywhere: bool) -> Stateful<Div> {
    div()
        .id(id)
        .h(px(28.))
        .px_2()
        .flex()
        .items_center()
        .rounded_lg()
        .cursor_pointer()
        .when(on, |d| d.bg(rgb(t.selected)))
        .when(!on, |d| d.text_color(rgb(t.dim)).hover(|s| s.bg(rgb(t.hover))))
        .child(label)
        .on_click(cx.listener(move |this, _, _, cx| this.set_search_everywhere(everywhere, cx)))
}

fn network_label(uri: &str) -> SharedString {
    let rest = uri.split("://").nth(1).unwrap_or(uri).trim_start_matches('/');
    if rest.is_empty() { uri.to_string() } else { rest.to_string() }.into()
}

fn place_icon_names(path: &Path) -> Vec<String> {
    vec![fsops::folder_icon_name(path).unwrap_or("folder").to_string(), "folder".to_string()]
}

struct RowCtx {
    t: Theme,
    pane_ix: usize,
    selected: bool,
    cursor: bool,
    cut: bool,
    rename: Option<TextBuf>,
    edit_scroll: f32,
    drag: Arc<Vec<PathBuf>>,
    searching: bool,
    icon_px: f32,
    row_h: f32,
    cell_w: f32,
    cell_h: f32,
    density: Density,
    thumbs: bool,
    single: bool,
    show_date: bool,
    show_kind: bool,
    show_tags: bool,
    alpha: f32,
    size_text: SharedString,
    display_name: SharedString,
    date_text: SharedString,
    checkboxes: bool,
    show_git: bool,
    git: Option<SharedString>,
    col_size: f32,
    col_date: f32,
    col_kind: f32,
    grid_sizes: bool,
}

fn group_header(t: Theme, label: SharedString) -> Div {
    div()
        .w_full()
        .h(px(26.))
        .px_3()
        .flex()
        .items_center()
        .text_xs()
        .text_color(rgb(t.dim))
        .child(label)
}

fn tile_row(density: Density, height: f32) -> Div {
    div()
        .w_full()
        .flex()
        .flex_row()
        .gap(px(density.tile_gap()))
        .px(px(density.tile_inset()))
        .h(px(height))
}

fn listing_body(density: Density, tiled: bool, body: AnyElement) -> AnyElement {
    if tiled {
        div().size_full().pt(px(density.tile_gap())).child(body).into_any_element()
    } else {
        body
    }
}

fn drag_payload(e: &Entry, c: &RowCtx) -> DragFiles {
    let (paths, label) = if c.selected && c.drag.len() > 1 {
        (c.drag.clone(), format!("{} items", c.drag.len()).into())
    } else {
        (Arc::new(vec![e.path.clone()]), e.name.clone())
    };
    DragFiles { paths, label, pos: Point::default(), theme: c.t }
}

/// Shared interactions for details rows and grid cells.
fn wire_entry(mut el: Stateful<Div>, ix: usize, e: &Entry, c: &RowCtx, cx: &mut Context<FilesApp>) -> Stateful<Div> {
    let pane_ix = c.pane_ix;
    let accent_bg = mix(c.t.surface, c.t.accent, 0.45);
    let is_dir = e.is_dir;
    let entry_path = e.path.clone();
    el = el
        .when(c.single, |d| d.cursor_pointer())
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                if this.menu_blocks_listing() {
                    this.row_consumed = true;
                    cx.stop_propagation();
                    return;
                }
                this.row_consumed = true;
            }),
        )
        .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
            if this.menu_blocks_listing() {
                this.row_consumed = true;
                cx.stop_propagation();
                return;
            }
            window.focus(&this.focus, cx);
            this.click_row(pane_ix, ix, ev.modifiers(), ev.click_count(), cx);
        }))
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                if this.menu_blocks_listing() {
                    this.row_consumed = true;
                    cx.stop_propagation();
                    return;
                }
                this.row_consumed = true;
                this.leave_fields(cx);
                this.tab_mut().active_pane = pane_ix;
                if !this.pane().is_selected_ix(ix) {
                    this.pane_mut().select_only(ix);
                }
                this.update_preview();
                this.enrich_preview(cx);
                let items = this.item_menu_items();
                dbg_log!("context menu on item {ix}");
                this.open_menu(items, ev.position, cx);
            }),
        )
        .on_mouse_down(
            MouseButton::Middle,
            cx.listener(move |this, _, _, cx| {
                if is_dir && this.cfg.middle_click_tab {
                    this.new_tab_at(entry_path.clone(), cx);
                }
            }),
        )
        .on_drag(drag_payload(e, c), |d: &DragFiles, pos, _, cx| {
            dbg_log!("drag started: {}", d.label);
            let mut d = d.clone();
            d.pos = pos;
            cx.new(|_| d)
        })
        // Lets the drag continue into other applications (Wayland).
        .external_drag_payload::<DragFiles>(|d, _, _| {
            Some(ExternalDragPayload::Files(FileDragPaths::new(
                d.paths.iter().map(|p| (p.clone(), p.is_dir())),
            )))
        });
    if is_dir {
        let (t1, t2) = (e.path.clone(), e.path.clone());
        el = el
            .drag_over::<DragFiles>(move |s, _, _, _| s.bg(rgb(accent_bg)))
            .on_drop(cx.listener(move |this, d: &DragFiles, window, cx| {
                this.drop_files((*d.paths).clone(), t1.clone(), window.modifiers(), cx);
            }))
            .on_drop(cx.listener(move |this, ext: &ExternalPaths, window, cx| {
                this.drop_files(ext.0.to_vec(), t2.clone(), window.modifiers(), cx);
            }));
    }
    el
}

// ----------------------------------------------------------------------------------------------
// Main view
// ----------------------------------------------------------------------------------------------

fn register_actions(el: Div, cx: &mut Context<FilesApp>) -> Div {
    el.on_action(cx.listener(|this, _: &MoveUp, _, cx| {
        if this.dialog.is_some() { return; }
        if this.menu.is_some() { this.menu_nav(MenuKey::Up, cx) } else { this.move_vertical(-1, false, cx) }
    }))
    .on_action(cx.listener(|this, _: &MoveDown, _, cx| {
        if this.dialog.is_some() { return; }
        if this.menu.is_some() { this.menu_nav(MenuKey::Down, cx) } else { this.move_vertical(1, false, cx) }
    }))
    .on_action(cx.listener(|this, _: &MoveLeft, _, cx| {
        if this.dialog.is_some() { return; }
        if this.menu.is_some() { this.menu_nav(MenuKey::Left, cx) } else { this.move_horizontal(-1, cx) }
    }))
    .on_action(cx.listener(|this, _: &MoveRight, _, cx| {
        if this.dialog.is_some() { return; }
        if this.menu.is_some() { this.menu_nav(MenuKey::Right, cx) } else { this.move_horizontal(1, cx) }
    }))
    .on_action(cx.listener(|this, _: &OpenSelected, window, cx| {
        if this.dialog.is_some() { this.activate_dialog_button(window, cx); }
        else if this.menu.is_some() { this.menu_nav(MenuKey::Enter, cx) }
        else { this.open_selected(cx) }
    }))
    .on_action(cx.listener(|this, _: &ExtendUp, _, cx| { if this.dialog.is_none() && this.menu.is_none() { this.move_vertical(-1, true, cx) } }))
    .on_action(cx.listener(|this, _: &ExtendDown, _, cx| { if this.dialog.is_none() && this.menu.is_none() { this.move_vertical(1, true, cx) } }))
    .on_action(cx.listener(|this, _: &SelectFirst, _, cx| { if this.dialog.is_none() && this.menu.is_none() { this.select_edge(false, cx) } }))
    .on_action(cx.listener(|this, _: &SelectLast, _, cx| { if this.dialog.is_none() && this.menu.is_none() { this.select_edge(true, cx) } }))
    .on_action(cx.listener(|this, _: &SelectAll, _, cx| { if this.dialog.is_none() && this.menu.is_none() { this.select_all(cx) } }))
    .on_action(cx.listener(|this, _: &GoUp, _, cx| { if this.menu.is_none() { this.go_up(cx) } }))
    .on_action(cx.listener(|this, _: &GoBack, _, cx| {
        if this.dialog.is_none() && this.menu.is_none() && !this.type_ahead_active() { this.go_back(cx) }
    }))
    .on_action(cx.listener(|this, _: &GoForward, _, cx| { if this.menu.is_none() { this.go_forward(cx) } }))
    .on_action(cx.listener(|this, _: &Refresh, _, cx| { if this.menu.is_none() { this.refresh(cx) } }))
    .on_action(cx.listener(|this, _: &NewTab, _, cx| { if this.menu.is_none() { this.new_tab(cx) } }))
    .on_action(cx.listener(|this, _: &CloseTab, _, cx| {
        if this.menu.is_some() { return; }
        let i = this.active;
        this.close_tab(i, cx)
    }))
    .on_action(cx.listener(|this, _: &NextTab, _, cx| {
        if this.menu.is_some() { return; }
        let n = this.tabs.len();
        this.switch_tab((this.active + 1) % n, cx)
    }))
    .on_action(cx.listener(|this, _: &PrevTab, _, cx| {
        if this.menu.is_some() { return; }
        let n = this.tabs.len();
        this.switch_tab((this.active + n - 1) % n, cx)
    }))
    .on_action(cx.listener(|this, _: &ToggleHidden, _, cx| { if this.menu.is_none() { this.toggle_hidden(cx) } }))
    .on_action(cx.listener(|this, _: &TrashSelected, _, cx| { if this.dialog.is_none() && this.menu.is_none() { this.trash_selected(cx) } }))
    .on_action(cx.listener(|this, _: &DeletePermanent, _, cx| { if this.dialog.is_none() && this.menu.is_none() { this.ask_delete_permanent(cx) } }))
    .on_action(cx.listener(|this, _: &Cut, _, cx| { if this.dialog.is_none() && this.menu.is_none() { this.copy_selection(true, cx) } }))
    .on_action(cx.listener(|this, _: &Copy, _, cx| { if this.dialog.is_none() && this.menu.is_none() { this.copy_selection(false, cx) } }))
    .on_action(cx.listener(|this, _: &Paste, _, cx| { if this.menu.is_none() { this.paste(cx) } }))
    .on_action(cx.listener(|this, _: &Rename, _, cx| { if this.dialog.is_none() && this.menu.is_none() { this.begin_rename(cx) } }))
    .on_action(cx.listener(|this, _: &NewFolder, _, cx| { if this.menu.is_none() { this.new_item(NewKind::Folder, cx) } }))
    .on_action(cx.listener(|this, _: &NewFile, _, cx| { if this.menu.is_none() { this.new_item(NewKind::File, cx) } }))
    .on_action(cx.listener(|this, _: &Undo, _, cx| { if this.menu.is_none() { this.undo(cx) } }))
    .on_action(cx.listener(|this, _: &Redo, _, cx| { if this.menu.is_none() { this.redo(cx) } }))
    .on_action(cx.listener(|this, _: &Properties, _, cx| { if this.menu.is_none() { this.open_properties(cx) } }))
    .on_action(cx.listener(|this, _: &FocusAddress, _, cx| {
        if this.menu.is_some() { return; }
        let p = if fsops::is_home_page(&this.pane().path) { String::new() } else { this.pane().display_path().display().to_string() };
        this.start_edit(Edit::Address, p, cx)
    }))
    .on_action(cx.listener(|this, _: &FocusSearch, _, cx| {
        if this.menu.is_some() { return; }
        let f = this.pane().filter.clone();
        this.start_edit(Edit::Address, f, cx)
    }))
    .on_action(cx.listener(|this, _: &SearchContents, _, cx| { if this.menu.is_none() { this.start_content_search(cx) } }))
    .on_action(cx.listener(|this, _: &TogglePreview, _, cx| {
        if this.dialog.is_none() && this.menu.is_none() && !this.type_ahead_active() { this.toggle_preview(cx) }
    }))
    .on_action(cx.listener(|this, _: &ToggleDual, _, cx| { if this.menu.is_none() { this.toggle_dual(cx) } }))
    .on_action(cx.listener(|this, _: &SwitchPane, _, cx| { if this.menu.is_none() { this.switch_pane(cx) } }))
    .on_action(cx.listener(|this, _: &CopyToOther, _, cx| { if this.menu.is_none() { this.to_other_pane(false, cx) } }))
    .on_action(cx.listener(|this, _: &MoveToOther, _, cx| { if this.menu.is_none() { this.to_other_pane(true, cx) } }))
    .on_action(cx.listener(|this, _: &ViewDetails, _, cx| { if this.menu.is_none() { this.set_view(ViewMode::Details, cx) } }))
    .on_action(cx.listener(|this, _: &ViewGrid, _, cx| { if this.menu.is_none() { this.set_view(ViewMode::Grid, cx) } }))
    .on_action(cx.listener(|this, _: &ViewColumns, _, cx| { if this.menu.is_none() { this.set_view(ViewMode::Columns, cx) } }))
    .on_action(cx.listener(|this, _: &ViewList, _, cx| { if this.menu.is_none() { this.set_view(ViewMode::List, cx) } }))
    .on_action(cx.listener(|this, _: &ViewCards, _, cx| { if this.menu.is_none() { this.set_view(ViewMode::Cards, cx) } }))
    .on_action(cx.listener(|this, _: &ViewAdaptive, _, cx| { if this.menu.is_none() { this.set_view(ViewMode::Adaptive, cx) } }))
    .on_action(cx.listener(|this, _: &ReopenTab, _, cx| { if this.menu.is_none() { this.reopen_tab(cx) } }))
    .on_action(cx.listener(|this, _: &SmartExtract, _, cx| { if this.menu.is_none() { this.smart_extract(cx) } }))
    .on_action(cx.listener(|this, _: &OpenPalette, _, cx| { if this.menu.is_none() { this.open_palette(cx) } }))
    .on_action(cx.listener(|this, _: &OpenTerminal, _, cx| { if this.menu.is_none() { this.open_terminal(cx) } }))
    .on_action(cx.listener(|this, _: &CopyPath, _, cx| { if this.menu.is_none() { this.copy_path(cx) } }))
    .on_action(cx.listener(|this, _: &Escape, _, cx| this.on_escape(cx)))
    .on_action(cx.listener(|this, _: &ZoomIn, _, cx| { if this.menu.is_none() { this.zoom(1, cx) } }))
    .on_action(cx.listener(|this, _: &ZoomOut, _, cx| { if this.menu.is_none() { this.zoom(-1, cx) } }))
    .on_action(cx.listener(|this, _: &ZoomReset, _, cx| { if this.menu.is_none() { this.zoom_reset(cx) } }))
    .on_action(cx.listener(|this, _: &Quit, window, cx| this.request_quit(window, cx)))
    .on_action(cx.listener(|this, _: &OpenSettings, _, cx| {
        if matches!(this.dialog.as_ref(), Some(Dialog::Settings)) {
            this.dialog = None;
        } else {
            this.set_dialog(Dialog::Settings);
        }
        cx.notify();
    }))
    .on_action(cx.listener(|this, _: &ToggleFolders, _, cx| { if this.menu.is_none() { this.run_menu_action(MenuAction::ToggleFoldersPanel, cx) } }))
}

impl Render for FilesApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        fsops::set_icon_scale(window.scale_factor());
        let settings_open = matches!(self.dialog.as_ref(), Some(Dialog::Settings));
        let title = if settings_open {
            "Settings - kfiles Alpha".to_string()
        } else if fsops::is_home_page(&self.pane().path) {
            format!("{} - kfiles Alpha", fsops::start_page_label())
        } else {
            format!("{} - kfiles Alpha", self.pane().display_path().display())
        };
        if title != self.last_title {
            window.set_window_title(&title);
            self.last_title = title;
        }
        window.set_background_appearance(self.cfg.window_background());
        window.set_rem_size(px(rem_for_ui_text(self.cfg.ui_text)));
        cx.set_reduce_motion(!self.cfg.animations);

        // Grid columns depend on the space available to a pane.
        let vw = f32::from(window.viewport_size().width);
        self.vw = vw;
        self.vh = f32::from(window.viewport_size().height);
        let bounds = window.bounds();
        if self.remember_window_bounds(
            f32::from(bounds.origin.x) as i32,
            f32::from(bounds.origin.y) as i32,
            f32::from(bounds.size.width) as u32,
            f32::from(bounds.size.height) as u32,
        ) {
            self.schedule_save(cx);
        }
        let panes = self.tab().panes.len() as f32;
        let avail = vw
            - self.cfg.sidebar_width as f32
            - if self.cfg.preview { PREVIEW_W } else { 0.0 }
            - if self.cfg.folders_panel { TREE_W } else { 0.0 };
        let cell_w = match self.layout() {
            ViewMode::List => list_dims(self.cfg.list_icon, self.cfg.density).0,
            ViewMode::Cards => cards_dims(self.cfg.grid_icon, self.cfg.density).0,
            _ => grid_dims_for(self.cfg.grid_icon, self.cfg.density, self.cfg.grid_sizes).0,
        };
        self.pane_w = avail / panes;
        self.grid_cols = tile_cols(self.pane_w, cell_w, self.cfg.density);

        let t = self.theme;
        let tabs = if self.cfg.hide_single_tab && self.tabs.len() < 2 {
            None
        } else {
            Some(self.render_tabs(cx))
        };
        if self.edit.is_some() {
            let field_w = EDIT_FIELD.lock().ok().and_then(|g| *g).map(|(_, w)| w).unwrap_or(240.0);
            let caret_x = text_prefix_width(window, &self.edit_buf.text, self.edit_buf.caret);
            if caret_x < self.edit_scroll {
                self.edit_scroll = caret_x;
            } else if caret_x > self.edit_scroll + field_w - 8.0 {
                self.edit_scroll = (caret_x - field_w + 8.0).max(0.0);
            }
        } else {
            self.edit_scroll = 0.0;
        }
        let toolbar = self.render_toolbar(window, cx);
        let cmdbar = if self.cfg.show_command_bar { Some(self.render_commandbar(cx)) } else { None };
        let sidebar = self.render_sidebar(cx);
        let settings_page = if settings_open { Some(self.render_settings_page(cx)) } else { None };
        let tree = if !settings_open && self.cfg.folders_panel {
            let panel = self.render_tree(cx);
            Some(match self.motion(150) {
                Some(dur) => div()
                    .flex_none()
                    .h_full()
                    .child(panel)
                    .with_animation(
                        "tree-in",
                        Animation::new(dur).with_easing(ease_out_quint()),
                        |el, d| el.opacity(d).ml(px(-18.0 * (1.0 - d))),
                    )
                    .into_any_element(),
                None => panel,
            })
        } else {
            None
        };
        let preview = if settings_open { None } else { self.render_preview() };
        let status = if self.cfg.status_bar { Some(self.render_status(cx)) } else { None };
        let menu = self.render_menu(window, cx);
        let dialog = self.render_dialog(cx);
        let palette = self.render_palette(window, cx);
        let recent_dirs = self.render_recent_dirs(cx);
        let center = self.render_status_center(cx);

        let mut pane_row = div().flex().flex_row().flex_1().overflow_hidden();
        for i in 0..self.tab().panes.len() {
            let pane = self.render_pane(i, cx);
            pane_row = pane_row.child(if i == 1 {
                div().flex().flex_1().overflow_hidden().border_l_1().border_color(rgb(t.border)).child(pane)
            } else {
                div().flex().flex_1().overflow_hidden().child(pane)
            });
        }

        let root = div()
            .key_context(match (self.edit.is_some(), self.dialog.is_some(), self.menu.is_some(), self.type_ahead_active()) {
                (true, true, _, _) => "KFiles Editing Dialog",
                (true, false, _, _) => "KFiles Editing",
                (false, true, _, _) => "KFiles Dialog",
                (false, false, true, _) => "KFiles Menu",
                (false, false, false, true) => "KFiles TypeAhead",
                (false, false, false, false) => "KFiles",
            })
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| this.on_key(ev, window, cx)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    if matches!(this.edit, Some(Edit::Address | Edit::Palette)) {
                        this.leave_fields(cx);
                        window.focus(&this.focus, cx);
                    }
                }),
            )
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, window, cx| {
                if this.edit_drag && this.edit.is_some() {
                    let left = EDIT_FIELD.lock().ok().and_then(|g| *g).map(|(l, _)| l).unwrap_or(f32::from(ev.position.x));
                    let x = f32::from(ev.position.x) - left + this.edit_scroll;
                    let caret = caret_at_x(window, &this.edit_buf.text, x);
                    this.edit_buf.set_caret(caret, true);
                    cx.notify();
                }
                if this.sb_drag.is_some() {
                    this.sb_move(f32::from(ev.position.y), cx);
                }
                if this.band.is_some() {
                    this.band_move(f32::from(ev.position.x), f32::from(ev.position.y), cx);
                }
                this.drag_props_resize(f32::from(ev.position.x), f32::from(ev.position.y), cx);
                this.drag_col(f32::from(ev.position.x), cx);
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, ev: &MouseUpEvent, window, cx| {
                this.edit_drag = false;
                this.sb_drag = None;
                this.finish_props_resize();
                this.finish_col_drag();
                if this.band.is_some() {
                    this.band_end(cx);
                }
                this.finish_tab_drag(ev.position, window, cx);
            }))
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Back),
                cx.listener(|this, _, _, cx| this.go_back(cx)),
            )
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Forward),
                cx.listener(|this, _, _, cx| this.go_forward(cx)),
            );
        register_actions(root, cx)
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(fill(t.bg, self.cfg.chrome_alpha()))
            .text_color(rgb(t.text))
            .text_sm()
            .when_some(self.font.clone(), |d, f| d.font_family(f))
            .children(tabs)
            .child(toolbar)
            .children(cmdbar)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_1()
                    .overflow_hidden()
                    .child(sidebar)
                    .children(if settings_open {
                        None
                    } else {
                        tree
                    })
                    .children(if settings_open { settings_page } else { Some(pane_row.into_any_element()) })
                    .children(preview),
            )
            .children(status)
            .children(center)
            .children(menu)
            .children(dialog)
            .children(recent_dirs)
            .children(palette)
    }
}

impl FilesApp {
    // ----- tabs ---------------------------------------------------------------------------------

    pub fn render_tabs(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let mut bar =
            div().flex().flex_row().items_center().gap_1().px_3().h(px(44.)).flex_none().bg(fill(t.tabbar, self.cfg.chrome_alpha()));
        let closable = self.tabs.len() > 1;
        for (ix, tab) in self.tabs.iter().enumerate() {
            let active = ix == self.active;
            let path = &tab.panes[tab.active_pane].path;
            let title: SharedString = if fsops::is_home_page(path) {
                fsops::start_page_label().into()
            } else if *path == fsops::home_dir() {
                fsops::personal_folder_label().into()
            } else {
                match path.file_name() {
                    Some(n) => n.to_string_lossy().into_owned().into(),
                    None => "/".into(),
                }
            };
            let tab_icon = if fsops::is_home_page(path) {
                fsops::lookup_icon(&["computer".to_string(), "user-desktop".to_string(), "drive-harddisk".to_string()])
            } else {
                fsops::icon_for_path(path)
            };
            let drag_title = title.clone();
            bar = bar.child(
                div()
                    .id(("tab-chip", ix))
                    .flex()
                    .flex_row()
                    .items_center()
                    .h(px(32.))
                    .w(px(188.))
                    .rounded_lg()
                    .bg(fill(if active { t.surface } else { t.tabbar }, self.cfg.chrome_alpha()))
                    .when(active, |d| d.border_1().border_color(fill(t.border, self.cfg.chrome_alpha())))
                    .on_drag(TabDrag { ix, title: drag_title, theme: t }, |drag, _, _, cx| {
                        cx.new(|_| drag.clone())
                    })
                    .on_drag_move(cx.listener(move |this, ev: &DragMoveEvent<TabDrag>, window, cx| {
                        let pos = ev.event.position;
                        let size = window.viewport_size();
                        let outside = pos.x < px(0.) || pos.y < px(0.) || pos.x > size.width || pos.y > size.height;
                        this.note_tab_drag(ev.drag(cx).ix, outside);
                    }))
                    .child(div().flex_none().pl_2().child(icon_el(&tab_icon, true, 16., &t)))
                    .child(
                        div()
                            .id(("tab", ix))
                            .flex_1()
                            .overflow_hidden()
                            .px_2()
                            .truncate()
                            .cursor_pointer()
                            .text_color(rgb(if active { t.text } else { t.dim }))
                            .child(title)
                            .on_click(cx.listener(move |this, _, _, cx| this.switch_tab(ix, cx)))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, _| this.begin_tab_drag(ix)),
                            )
                            .on_mouse_down(
                                MouseButton::Middle,
                                cx.listener(move |this, _, _, cx| this.close_tab(ix, cx)),
                            ),
                    )
                    .when(closable, |d| {
                        d.child(
                            div()
                                .id(("tab-close", ix))
                                .flex_none()
                                .mr_2()
                                .px_1()
                                .rounded_sm()
                                .cursor_pointer()
                                .text_color(rgb(t.dim))
                                .hover(|s| s.bg(rgb(t.hover)))
                                .child("×")
                                .on_click(cx.listener(move |this, _, _, cx| this.close_tab(ix, cx))),
                        )
                    }),
            );
        }
        bar.child(
            div()
                .id("tab-new")
                .flex_none()
                .px_2()
                .h(px(28.))
                .flex()
                .items_center()
                .rounded_lg()
                .cursor_pointer()
                .text_color(rgb(t.dim))
                .hover(|s| s.bg(rgb(t.hover)))
                .child("+")
                .on_click(cx.listener(|this, _, _, cx| this.new_tab(cx))),
        )
        .into_any_element()
    }

    // ----- toolbar: nav buttons, breadcrumbs, search --------------------------------------------

    pub fn render_toolbar(&mut self, _window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let pane = self.pane();
        let can_back = !pane.back.is_empty();
        let can_forward = !pane.forward.is_empty();

        let home = fsops::home_dir();
        let mut crumbs: Vec<(SharedString, PathBuf)> = Vec::new();
        if fsops::is_home_page(&pane.path) {
            crumbs.push((fsops::start_page_label().into(), fsops::home_page()));
        } else if let Ok(rel) = pane.path.strip_prefix(&home) {
            crumbs.push((fsops::personal_folder_label().into(), home.clone()));
            let mut acc = home.clone();
            for c in rel.components() {
                acc.push(c);
                crumbs.push((c.as_os_str().to_string_lossy().into_owned().into(), acc.clone()));
            }
        } else {
            let mut acc = PathBuf::new();
            for comp in pane.path.components() {
                acc.push(comp);
                let label: SharedString = match comp {
                    std::path::Component::RootDir => "/".into(),
                    other => other.as_os_str().to_string_lossy().into_owned().into(),
                };
                crumbs.push((label, acc.clone()));
            }
        }
        if let Some(inner) = &pane.archive_inner {
            let mut acc = pane.path.clone();
            for c in inner.components() {
                acc.push(c);
                crumbs.push((c.as_os_str().to_string_lossy().into_owned().into(), acc.clone()));
            }
        }

        // Keep the current folder visible: fold the leading crumbs into a "…" menu when too long.
        let avail = (self.vw - 420.0).max(220.0);
        let est = |l: &str| fsops::text_units(l) as f32 * 7.6 + 32.0;
        let mut used = 0.0;
        let mut first_visible = crumbs.len();
        for (i, (l, _)) in crumbs.iter().enumerate().rev() {
            let w = est(l).min(300.0);
            if used + w > avail - 44.0 && i + 1 < crumbs.len() {
                break;
            }
            used += w;
            first_visible = i;
        }
        let hidden: Vec<(SharedString, PathBuf)> = crumbs[..first_visible].to_vec();
        let editing_addr = matches!(self.edit, Some(Edit::Address));
        let mut path_bar = div()
            .flex()
            .flex_row()
            .items_center()
            .flex_1()
            .h(px(36.))
            .px_1()
            .overflow_hidden()
            .rounded_xl()
            .relative()
            .bg(fill(t.surface, self.cfg.content_alpha()))
            .border_1()
            .border_color(rgb(if editing_addr { t.accent } else { t.border }))
            .when(!editing_addr, |d| d.hover(|s| s.border_color(rgb(t.accent))));

        if editing_addr {
            path_bar = path_bar
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .flex_none()
                        .px_2()
                        .child(icon_named("edit-find", 18., t.dim).unwrap_or_else(|| div().text_color(rgb(t.dim)).child("⌕").into_any_element())),
                )
                .child(div().flex_1().px_2().child(text_field(&self.edit_buf, &t, self.edit_scroll, cx)))
                .when(self.edit_buf.text.is_empty(), |d| {
                    d.child(div().absolute().left(px(32.)).text_color(rgb(t.dim)).child("Path, smb://, search, ?contents, or > command"))
                });
        } else if !self.cfg.address_breadcrumbs {
            let label = if fsops::is_home_page(&pane.path) {
                fsops::start_page_label().to_string()
            } else {
                pane.display_path().display().to_string()
            };
            path_bar = path_bar.child(
                div()
                    .id("addr-path")
                    .flex_1()
                    .px_2()
                    .truncate()
                    .cursor_text()
                    .child(SharedString::from(label))
                    .on_click(cx.listener(|this, _, _, cx| {
                        let p = if fsops::is_home_page(&this.pane().path) {
                            String::new()
                        } else {
                            this.pane().display_path().display().to_string()
                        };
                        this.start_edit(Edit::Address, p, cx);
                    })),
            );
            if !self.pane().filter.is_empty() || self.pane().type_filter != TypeFilter::All {
                let mut label = String::new();
                if let Some(kind) = self.pane().type_filter.label() {
                    label.push_str(kind);
                }
                if !self.pane().filter.is_empty() {
                    if !label.is_empty() {
                        label.push_str(" · ");
                    }
                    label.push_str(&self.pane().filter);
                }
                path_bar = path_bar.child(
                    div().flex_none().px_2().text_color(rgb(t.dim)).child(format!("Filter: {label}")),
                );
            }
            path_bar = path_bar.child(
                div()
                    .id("addr-search")
                    .flex_none()
                    .w(px(28.))
                    .h_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_md()
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(t.hover)))
                    .child(icon_named("edit-find", 18., t.dim).unwrap_or_else(|| {
                        icon_named("system-search", 18., t.dim).unwrap_or_else(|| div().text_color(rgb(t.dim)).child("⌕").into_any_element())
                    }))
                    .on_click(cx.listener(|this, _, _, cx| {
                        let p = if fsops::is_home_page(&this.pane().path) { String::new() } else { this.pane().display_path().display().to_string() };
                        this.start_edit(Edit::Address, p, cx);
                    })),
            );
        } else {
            let mut prev: Option<PathBuf> = None;
            if !hidden.is_empty() {
                prev = hidden.last().map(|c| c.1.clone());
                let items: Vec<MenuItem> = hidden
                    .iter()
                    .rev()
                    .map(|(l, p)| MenuItem::new(l.clone(), MenuAction::OpenPath(p.clone())).icon("folder"))
                    .collect();
                path_bar = path_bar.child(
                    div()
                        .id("crumb-more")
                        .flex_none()
                        .px_2()
                        .rounded_sm()
                        .cursor_pointer()
                        .hover(|s| s.bg(rgb(t.hover)))
                        .child("…")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_menu(items.clone(), window.mouse_position(), cx);
                        })),
                );
            }
            let crumb_count = crumbs.len();
            for (ix, (label, path)) in crumbs.into_iter().enumerate().skip(first_visible) {
                let label: SharedString = fsops::elide_middle(&label, 36).into();
                let current = ix + 1 == crumb_count;
                if let Some(parent) = prev.take() {
                    // Dolphin's breadcrumb arrows list the sibling folders.
                    path_bar = path_bar.child(
                        div()
                            .id(("crumb-sep", ix))
                            .flex_none()
                            .px_1()
                            .rounded_sm()
                            .cursor_pointer()
                            .text_color(rgb(t.dim))
                            .hover(|s| s.bg(rgb(t.hover)))
                            .child("›")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_subfolder_menu(parent.clone(), window.mouse_position(), cx);
                            })),
                    );
                }
                prev = Some(path.clone());
                let crumb_path = path.clone();
                let tab_path = path.clone();
                path_bar = path_bar.child(
                    div()
                        .id(("crumb", ix))
                        .flex_none()
                        .px_2()
                        .rounded_sm()
                        .cursor_pointer()
                        .text_color(rgb(if current { t.text } else { t.dim }))
                        .hover(|s| s.bg(rgb(t.hover)))
                        .child(label)
                        .on_click(cx.listener(move |this, _, _, cx| this.open_crumb(crumb_path.clone(), cx)))
                        .on_mouse_down(
                            MouseButton::Middle,
                            cx.listener(move |this, _, _, cx| {
                                if this.cfg.middle_click_tab {
                                    this.new_tab_at(tab_path.clone(), cx);
                                }
                            }),
                        ),
                );
            }
            if !self.pane().filter.is_empty() || self.pane().type_filter != TypeFilter::All {
                let mut label = String::new();
                if let Some(kind) = self.pane().type_filter.label() {
                    label.push_str(kind);
                }
                if !self.pane().filter.is_empty() {
                    if !label.is_empty() {
                        label.push_str(" · ");
                    }
                    label.push_str(&self.pane().filter);
                }
                path_bar = path_bar.child(
                    div().flex_none().px_2().text_color(rgb(t.dim)).child(format!("Filter: {label}")),
                );
            }
            // Clicking the empty part of the bar switches to the omnibar.
            path_bar = path_bar.child(div().id("addr-blank").flex_1().h_full().cursor_text().on_click(cx.listener(
                |this, _, _, cx| {
                    let p = if fsops::is_home_page(&this.pane().path) { String::new() } else { this.pane().display_path().display().to_string() };
                    this.start_edit(Edit::Address, p, cx);
                },
            )));
            path_bar = path_bar.child(
                div()
                    .id("addr-search")
                    .flex_none()
                    .w(px(28.))
                    .h_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_md()
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(t.hover)))
                    .child(icon_named("edit-find", 18., t.dim).unwrap_or_else(|| {
                        icon_named("system-search", 18., t.dim).unwrap_or_else(|| div().text_color(rgb(t.dim)).child("⌕").into_any_element())
                    }))
                    .on_click(cx.listener(|this, _, _, cx| {
                        let p = if fsops::is_home_page(&this.pane().path) { String::new() } else { this.pane().display_path().display().to_string() };
                        this.start_edit(Edit::Address, p, cx);
                    })),
            );
        }

        div()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .px_3()
            .h(px(52.))
            .flex_none()
            .bg(fill(t.bg, self.cfg.chrome_alpha()))
            .child(icon_button(t, self.cfg.chrome_alpha(), "btn-back", "go-previous", "←", can_back).on_click(cx.listener(|this, _, _, cx| this.go_back(cx))))
            .child(icon_button(t, self.cfg.chrome_alpha(), "btn-forward", "go-next", "→", can_forward).on_click(cx.listener(|this, _, _, cx| this.go_forward(cx))))
            .child(path_bar)
            .when(editing_addr, |bar| {
                let everywhere = self.search_everywhere;
                bar.child(scope_chip(t, "scope-here", "This folder", !everywhere, cx, false))
                    .child(scope_chip(t, "scope-all", "Everywhere", everywhere, cx, true))
            })
            .into_any_element()
    }

    // ----- command bar --------------------------------------------------------------------------

    pub fn render_commandbar(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let has_sel = self.pane().has_visible_selection();
        let can_paste = !self.pane().in_trash() && !self.pane().in_archive() && !fsops::is_home_page(&self.pane().path);
        let can_create = can_paste && self.pane().search.is_none();
        let dual = self.tab().panes.len() > 1;
        let a = self.cfg.chrome_alpha();

        let create = div()
            .id("c-new")
            .flex()
            .flex_row()
            .items_center()
            .gap_1p5()
            .flex_none()
            .h(px(34.))
            .px_3()
            .rounded_xl()
            .bg(rgb(t.accent))
            .text_color(rgb(on_accent(t.accent)))
            .when(!can_create, |d| d.opacity(0.38))
            .when(can_create, |d| {
                d.cursor_pointer().hover(|s| s.opacity(0.92)).on_click(cx.listener(|this, _, window, cx| {
                    let items = this.new_menu_items();
                    this.open_menu(items, window.mouse_position(), cx);
                }))
            })
            .children(icon_named("list-add", 18., on_accent(t.accent)))
            .child("New");

        div()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .px_3()
            .h(px(48.))
            .flex_none()
            .overflow_hidden()
            .bg(fill(t.bg, a))
            .border_b_1()
            .border_color(fill(t.border, a))
            .child(create)
            .child(
                tool_cluster(t, a)
                    .child(icon_cmd(t, a, "c-cut", "edit-cut", "Cut", has_sel, false).when(has_sel, |d| d.on_click(cx.listener(|this, _, _, cx| this.copy_selection(true, cx)))))
                    .child(icon_cmd(t, a, "c-copy", "edit-copy", "Copy", has_sel, false).when(has_sel, |d| d.on_click(cx.listener(|this, _, _, cx| this.copy_selection(false, cx)))))
                    .child(icon_cmd(t, a, "c-paste", "edit-paste", "Paste", can_paste, false).on_click(cx.listener(|this, _, _, cx| this.paste(cx))))
                    .child(icon_cmd(t, a, "c-rename", "edit-rename", "Rename", has_sel, false).when(has_sel, |d| d.on_click(cx.listener(|this, _, _, cx| this.begin_rename(cx)))))
                    .child(icon_cmd(t, a, "c-delete", "user-trash", "Trash", has_sel, false).when(has_sel, |d| d.on_click(cx.listener(|this, _, _, cx| this.trash_selected(cx))))),
            )
            .child(
                tool_cluster(t, a)
                    .child(cmd_button(t, a, "c-sort", "view-sort", "Sort", true, false).on_click(cx.listener(|this, _, window, cx| {
                        let items = this.sort_menu_items();
                        this.open_menu(items, window.mouse_position(), cx);
                    })))
                    .child(cmd_button(t, a, "c-view", "view-list-icons", "View", true, false).on_click(cx.listener(|this, _, window, cx| {
                        let items = this.view_menu_items();
                        this.open_menu(items, window.mouse_position(), cx);
                    }))),
            )
            .child(div().flex_1())
            .child(
                tool_cluster(t, a)
                    .child(icon_cmd(t, a, "c-pal", "quickopen", "Command palette", true, false).on_click(cx.listener(|this, _, _, cx| this.open_palette(cx))))
                    .child(icon_cmd(t, a, "c-term", "utilities-terminal", "Terminal", true, false).on_click(cx.listener(|this, _, _, cx| this.open_terminal(cx))))
                    .child(icon_cmd(t, a, "c-dual", "view-split-left-right", "Split view", true, dual).on_click(cx.listener(|this, _, _, cx| this.toggle_dual(cx))))
                    .child(icon_cmd(t, a, "c-conf", "configure", "Settings", true, matches!(self.dialog.as_ref(), Some(Dialog::Settings))).on_click(cx.listener(|this, _, _, cx| {
                        if matches!(this.dialog.as_ref(), Some(Dialog::Settings)) {
                            this.dialog = None;
                        } else {
                            this.set_dialog(Dialog::Settings);
                        }
                        cx.notify();
                    }))),
            )
            .into_any_element()
    }

    // ----- sidebar ------------------------------------------------------------------------------

    fn sidebar_visible(&self) -> bool {
        true
    }

    pub fn render_sidebar(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let current = self.pane().path.clone();
        let mut col = div()
            .id("sidebar")
            .flex()
            .flex_col()
            .flex_none()
            .w(px(self.cfg.sidebar_width as f32))
            .gap_0p5()
            .p_3()
            .overflow_y_scroll()
            .bg(fill(t.sidebar, self.cfg.chrome_alpha()))
            .border_r_1()
            .border_color(fill(t.border, self.cfg.chrome_alpha()));

        let heading = |s: &'static str| div().px_2().pt_3().pb_1().text_xs().text_color(rgb(t.dim)).child(s.to_uppercase());
        let chrome = self.cfg.chrome_alpha();
        let row = |id: (&'static str, usize), active: bool| {
            div()
                .id(id)
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .h(px(34.))
                .px_2()
                .rounded_lg()
                .cursor_pointer()
                .when(active, |d| d.bg(fill(t.selected, lift(chrome))))
                .when(!active, |d| d.hover(|s| s.bg(fill(t.hover, lift(chrome)))))
        };
        let accent_bg = mix(t.sidebar, t.accent, 0.45);

        let home_icon = fsops::lookup_icon(&["computer".to_string(), "user-desktop".to_string(), "drive-harddisk".to_string()]);
        if self.cfg.show_places || self.cfg.show_trash {
            col = col.child(heading("Places"));
        }
        col = col.child(
            row(("homepage", 0), fsops::is_home_page(&current))
                .child(icon_el(&home_icon, true, 20., &t))
                .child(div().flex_1().child(fsops::start_page_label()))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.navigate(fsops::home_page(), cx);
                    window.focus(&this.focus, cx);
                }))
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                        let home = fsops::home_page();
                        let items = vec![
                            MenuItem::new("Open", MenuAction::OpenPath(home.clone())).icon("document-open"),
                            MenuItem::new("Open in New Tab", MenuAction::OpenPathNewTab(home.clone())).icon("tab-new"),
                            MenuItem::new("Open in Split View", MenuAction::OpenInSplit(home)).icon("view-split-left-right"),
                        ];
                        this.open_menu(items, ev.position, cx);
                    }),
                ),
        );
        let pins = if self.cfg.show_places { self.cfg.pins.clone() } else { Vec::new() };
        for (i, path) in pins.into_iter().enumerate() {
            if fsops::is_desktop_dir(&path) {
                continue;
            }
            let name: SharedString = if path == fsops::home_dir() {
                fsops::personal_folder_label().into()
            } else {
                path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "/".into()).into()
            };
            let icon = fsops::lookup_icon(&place_icon_names(&path));
            let (p1, p2, p3, p4) = (path.clone(), path.clone(), path.clone(), path.clone());
            col = col.child(
                row(("pin", i), path == current)
                    .child(icon_el(&icon, true, 20., &t))
                    .child(div().flex_1().truncate().child(name.clone()))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.navigate(p1.clone(), cx);
                        window.focus(&this.focus, cx);
                    }))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                            let items = this.sidebar_menu_items(p2.clone());
                            this.open_menu(items, ev.position, cx);
                        }),
                    )
                    .drag_over::<DragFiles>(move |s, _, _, _| s.bg(rgb(accent_bg)))
                    .on_drop(cx.listener(move |this, d: &DragFiles, window, cx| {
                        this.drop_files((*d.paths).clone(), p3.clone(), window.modifiers(), cx);
                    }))
                    .on_drop(cx.listener(move |this, ext: &ExternalPaths, window, cx| {
                        this.drop_files(ext.0.to_vec(), p4.clone(), window.modifiers(), cx);
                    }))
                    .on_drag(
                        PinDrag { path: path.clone(), label: name.clone(), theme: t },
                        |drag, _, _, cx| cx.new(|_| drag.clone()),
                    )
                    .drag_over::<PinDrag>(move |s, _, _, _| s.bg(rgb(accent_bg)))
                    .on_drop(cx.listener(move |this, drag: &PinDrag, _, cx| {
                        this.reorder_pin(drag.path.clone(), path.clone(), cx);
                    })),
            );
        }

        if self.cfg.show_trash {
        let trash = fsops::trash_files_dir();
        let trash_icon = fsops::lookup_icon(&["user-trash".to_string(), "folder".to_string()]);
        col = col.child(
            row(("trash", 0), current == trash)
                .child(icon_el(&trash_icon, true, 20., &t))
                .child(div().flex_1().child("Trash"))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.navigate(fsops::trash_files_dir(), cx);
                    window.focus(&this.focus, cx);
                }))
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                        let items = vec![
                            MenuItem::new("Open", MenuAction::OpenPath(fsops::trash_files_dir())).icon("document-open"),
                            MenuItem::new("Empty Trash", MenuAction::EmptyTrash).icon("trash-empty"),
                        ];
                        this.open_menu(items, ev.position, cx);
                    }),
                ),
        );
        }

        let visible_drives: Vec<_> = if self.cfg.show_devices {
            self.drives.iter().filter(|d| self.cfg.show_network || !d.remote).cloned().collect()
        } else {
            Vec::new()
        };
        if !visible_drives.is_empty() {
            col = col.child(heading("Devices"));
        }
        for (i, d) in visible_drives.into_iter().enumerate() {
            let icon = fsops::lookup_icon(&[drive_icon_name(&d).to_string(), "smartphone".to_string(), "kdeconnect".to_string(), "drive-harddisk".to_string(), "folder".to_string()]);
            let active = d.mounted && d.path == current;
            let used = 1.0 - d.free as f32 / d.total.max(1) as f32;
            let (d_click, d_menu) = (d.clone(), d.clone());
            let mut top = div()
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .child(icon_el(&icon, true, 20., &t))
                .child(div().flex_1().truncate().child(d.name.clone()));
            if let (true, true, Some(dev)) = (d.mounted, d.removable, d.device.clone()) {
                top = top.child(
                    div()
                        .id(("eject", i))
                        .flex_none()
                        .w(px(22.))
                        .h(px(22.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_sm()
                        .hover(|s| s.bg(rgb(t.hover)))
                        .child(icon_named("media-eject", 16., t.text).unwrap_or_else(|| div().child("⏏").into_any_element()))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.unmount_device(dev.clone(), true, cx);
                        })),
                );
            }
            let mut card = div()
                .id(("drive", i))
                .flex()
                .flex_col()
                .gap_1()
                .px_2()
                .py_1()
                .rounded_md()
                .cursor_pointer()
                .when(active, |x| x.bg(fill(t.selected, lift(chrome))))
                .when(!active, |x| x.hover(|s| s.bg(fill(t.hover, lift(chrome)))))
                .child(top);
            if d.mounted && d.total > 0 {
                card = card
                    .child(usage_bar(&t, ("dfill", i), used))
                    .child(div().text_xs().text_color(rgb(t.dim)).child(format!(
                        "{} free of {}",
                        fsops::format_size(d.free),
                        fsops::format_size(d.total)
                    )));
            } else if !d.mounted {
                card = card.child(
                    div().text_xs().text_color(rgb(t.dim)).child(format!("Not mounted - {}", fsops::format_size(d.total))),
                );
            }
            col = col.child(
                card.on_click(cx.listener(move |this, _, _, cx| this.open_drive(d_click.clone(), cx)))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                            let items = this.device_menu_items(&d_menu);
                            this.open_menu(items, ev.position, cx);
                        }),
                    ),
            );
        }

        if self.cfg.show_network {
            let places = self.cfg.network_places.clone();
            col = col.child(heading("Network"));
            col = col.child(
                row(("net-connect", 0), false)
                    .child(icon_el(&fsops::lookup_icon(&["network-server".to_string(), "network-wired".to_string()]), true, 20., &t))
                    .child(div().flex_1().child("Connect to server…"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        window.focus(&this.focus, cx);
                        this.start_edit(Edit::Address, "smb://".into(), cx);
                    })),
            );
            for (i, uri) in places.into_iter().enumerate() {
                let label = network_label(&uri);
                let open = uri.clone();
                let menu_uri = uri.clone();
                col = col.child(
                    row(("net", i), false)
                        .child(icon_el(&fsops::lookup_icon(&["folder-remote".to_string(), "network-server".to_string()]), true, 20., &t))
                        .child(div().flex_1().truncate().child(label))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            window.focus(&this.focus, cx);
                            this.open_network_place(open.clone(), cx);
                        }))
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                let items = vec![
                                    MenuItem::new("Open", MenuAction::OpenRemote(menu_uri.clone())).icon("document-open"),
                                    MenuItem::new("Remove", MenuAction::UnpinRemote(menu_uri.clone())).icon("bookmark-remove"),
                                ];
                                this.open_menu(items, ev.position, cx);
                            }),
                        ),
                );
            }
        }

        if self.cfg.tags {
            col = col.child(heading("Tags"));
            for (i, name) in self.all_tag_names().into_iter().enumerate() {
                let color = fsops::tag_color(&name);
                let label = name.clone();
                col = col.child(
                    row(("tag", i), false)
                        .child(div().w(px(12.)).h(px(12.)).rounded_full().flex_none().bg(rgb(color)))
                        .child(div().flex_1().child(SharedString::from(label.clone())))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            // Tags live in extended attributes, so finding them means walking a tree.
                            let home = fsops::home_dir();
                            this.navigate(home, cx);
                            this.start_search(fsops::SearchKind::Tag(name.clone()), format!("Files tagged {name}"), cx);
                        })),
                );
            }
        }
        col.into_any_element()
    }

    // ----- folders tree panel (F7) --------------------------------------------------------------

    pub fn render_tree(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let current = self.pane().path.clone();
        let rows = self.tree_rows();
        let folder_icon = fsops::lookup_icon(&["folder".to_string()]);
        let mut col = div()
            .id("tree")
            .flex()
            .flex_col()
            .flex_none()
            .w(px(TREE_W))
            .p_2()
            .overflow_y_scroll()
            .bg(fill(t.sidebar, self.cfg.chrome_alpha()))
            .border_r_1()
            .border_color(rgb(t.border))
            .child(div().px_2().pb_1().text_xs().text_color(rgb(t.dim)).child("Folders"));
        for (i, (depth, name, path, open)) in rows.into_iter().enumerate() {
            let active = path == current;
            let (p1, p2) = (path.clone(), path.clone());
            col = col.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .h(px(26.))
                    .pl(px(depth as f32 * 14.0))
                    .rounded_md()
                    .when(active, |d| d.bg(fill(t.selected, lift(self.cfg.chrome_alpha()))))
                    .child(
                        div()
                            .id(("tt", i))
                            .flex_none()
                            .w(px(18.))
                            .flex()
                            .justify_center()
                            .cursor_pointer()
                            .text_color(rgb(t.dim))
                            .child(if open { "▾" } else { "▸" })
                            .on_click(cx.listener(move |this, _, _, cx| this.toggle_expand(p1.clone(), cx))),
                    )
                    .child(
                        div()
                            .id(("tn", i))
                            .flex_1()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_1()
                            .overflow_hidden()
                            .cursor_pointer()
                            .when(!active, |d| d.hover(|s| s.bg(fill(t.hover, lift(self.cfg.chrome_alpha())))))
                            .child(icon_el(&folder_icon, true, 16., &t))
                            .child(div().truncate().child(name))
                            .on_click(cx.listener(move |this, _, _, cx| this.navigate(p2.clone(), cx))),
                    ),
            );
        }
        col.into_any_element()
    }

    // ----- panes --------------------------------------------------------------------------------

    pub fn render_pane(&mut self, pane_ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let dual = self.tab().panes.len() > 1;
        let active = self.tab().active_pane == pane_ix;
        let pane = &self.tab().panes[pane_ix];
        let path_text = if fsops::is_home_page(&pane.path) { fsops::start_page_label().to_string() } else { pane.display_path().display().to_string() };
        let search_label = pane.search.as_ref().map(|s| (s.label.clone(), s.running));

        let mut col = div()
            .id(("pane", pane_ix))
            .flex()
            .flex_col()
            .flex_1()
            .overflow_hidden()
            .bg(fill(t.surface, self.cfg.content_alpha()))
            .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                window.focus(&this.focus, cx);
                this.leave_fields(cx);
                if this.menu_blocks_listing() {
                    this.row_consumed = false;
                    this.band_consumed = false;
                    return;
                }
                if this.row_consumed {
                    this.row_consumed = false;
                } else if this.band_consumed {
                    this.band_consumed = false;
                    this.note_menu_closed();
                } else {
                    this.note_menu_closed();
                    this.tab_mut().active_pane = pane_ix;
                    this.clear_selection(cx);
                    if this.cfg.dblclick_up && ev.click_count() >= 2 {
                        this.go_up(cx);
                    }
                }
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                    if this.row_consumed {
                        this.row_consumed = false;
                        return;
                    }
                    this.leave_fields(cx);
                    this.tab_mut().active_pane = pane_ix;
                    this.pane_mut().clear_selection();
                    this.update_preview();
                    let items = this.background_menu_items();
                    dbg_log!("context menu on background");
                    this.open_menu(items, ev.position, cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                    if this.menu_blocks_listing() || this.row_consumed {
                        return;
                    }
                    this.band_start(pane_ix, f32::from(ev.position.x), f32::from(ev.position.y), ev.modifiers.control, cx);
                }),
            )
            .on_scroll(cx.listener(|this, ev: &ScrollEvent, _, cx| {
                if ev.modifiers.control {
                    let dy = f32::from(ev.delta.pixel_delta(px(16.)).y);
                    if dy != 0.0 {
                        this.zoom(if dy > 0.0 { 1 } else { -1 }, cx);
                    }
                    cx.stop_propagation();
                }
            }))
            .on_drop(cx.listener(move |this, d: &DragFiles, window, cx| {
                this.tab_mut().active_pane = pane_ix;
                if this.pane().in_trash() || this.pane().search.is_some() || fsops::is_home_page(&this.pane().path) {
                    return;
                }
                let dest = this.pane().display_path();
                this.drop_files((*d.paths).clone(), dest, window.modifiers(), cx);
            }))
            .on_drop(cx.listener(move |this, ext: &ExternalPaths, window, cx| {
                this.tab_mut().active_pane = pane_ix;
                if this.pane().in_trash() || this.pane().search.is_some() || fsops::is_home_page(&this.pane().path) {
                    return;
                }
                let dest = this.pane().display_path();
                this.drop_files(ext.0.to_vec(), dest, window.modifiers(), cx);
            }));

        if dual {
            col = col.child(
                div()
                    .h(px(26.))
                    .flex_none()
                    .px_3()
                    .flex()
                    .items_center()
                    .truncate()
                    .text_xs()
                    .text_color(rgb(if active { t.text } else { t.dim }))
                    .border_t_2()
                    .border_color(rgb(if active { t.accent } else { t.surface }))
                    .child(path_text),
            );
        }
        if let Some((label, running)) = search_label {
            col = col.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_3()
                    .h(px(30.))
                    .px_3()
                    .flex_none()
                    .bg(rgb(mix(t.surface, t.accent, 0.15)))
                    .child(div().flex_1().truncate().child(if running {
                        format!("{label} - searching…")
                    } else {
                        label.to_string()
                    }))
                    .child(
                        div()
                            .id(("search-close", pane_ix))
                            .px_2()
                            .rounded_sm()
                            .cursor_pointer()
                            .hover(|s| s.bg(rgb(t.hover)))
                            .child("Close search")
                            .on_click(cx.listener(|this, _, _, cx| this.exit_search(cx))),
                    ),
            );
        }

        let home = fsops::is_home_page(&self.tab().panes[pane_ix].path);
        let body = if home {
            self.render_home(cx)
        } else {
            match self.layout_for_pane(pane_ix) {
                ViewMode::Grid => self.render_grid(pane_ix, cx),
                ViewMode::List => self.render_list(pane_ix, cx),
                ViewMode::Cards => self.render_cards(pane_ix, cx),
                ViewMode::Columns => self.render_columns(pane_ix, cx),
                ViewMode::Details | ViewMode::Adaptive => self.render_details(pane_ix, cx),
            }
        };
        // Fade the listing in whenever the folder or layout changes.
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        self.tab().panes[pane_ix].path.hash(&mut hasher);
        (self.cfg.view as u8, pane_ix).hash(&mut hasher);
        let key = (hasher.finish() % 1_000_000_007) as usize;
        let body = div().flex().flex_col().flex_1().overflow_hidden().child(body);
        let body = match self.motion(160) {
            Some(dur) => body
                .with_animation(
                    ("nav", key),
                    Animation::new(dur).with_easing(ease_out_quint()),
                    |el, d| el.opacity(d).mt(px(18.0 * (1.0 - d))),
                )
                .into_any_element(),
            None => body.into_any_element(),
        };
        col.child(body).into_any_element()
    }

    fn scrollbar(&self, pane_ix: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let t = self.theme;
        let base = self.tab().panes.get(pane_ix)?.scroll.0.borrow().base_handle.clone();
        let view_h = f32::from(base.bounds().size.height);
        let max = f32::from(base.max_offset().y);
        if max <= 1.0 || view_h <= 0.0 {
            return None;
        }
        let off = (-f32::from(base.offset().y)).clamp(0.0, max);
        let thumb_h = (view_h * view_h / (view_h + max)).max(28.0);
        let top = off / max * (view_h - thumb_h).max(1.0);
        Some(
            div()
                .absolute()
                .top_0()
                .right_0()
                .h_full()
                .w(px(12.))
                .child(
                    div()
                        .id(("sb", pane_ix))
                        .absolute()
                        .top(px(top))
                        .right(px(2.))
                        .w(px(7.))
                        .h(px(thumb_h))
                        .rounded_full()
                        .cursor_pointer()
                        .bg(rgb(mix(t.text, t.surface, 0.65)))
                        .hover(|s| s.bg(rgb(mix(t.text, t.surface, 0.4))))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                if let Some(p) = this.tab().panes.get(pane_ix) {
                                    let b = p.scroll.0.borrow().base_handle.clone();
                                    let off = (-f32::from(b.offset().y)).max(0.0);
                                    this.sb_drag = Some((pane_ix, f32::from(ev.position.y), off));
                                }
                                cx.stop_propagation();
                            }),
                        ),
                )
                .into_any_element(),
        )
    }

    fn empty_state(&self, pane_ix: usize) -> Option<AnyElement> {
        let t = self.theme;
        let pane = &self.tab().panes[pane_ix];
        let msg: SharedString = if let Some(err) = &pane.error {
            err.clone()
        } else if pane.entries.is_empty() {
            match &pane.search {
                Some(s) if s.running => "Searching…".into(),
                Some(_) => "No results.".into(),
                None if !pane.filter.is_empty() || pane.type_filter != TypeFilter::All => "Nothing matches this filter.".into(),
                None => "This folder is empty.".into(),
            }
        } else {
            return None;
        };
        let show_icon = pane.error.is_none();
        Some(
            div()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_2()
                .p_8()
                .text_color(rgb(t.dim))
                .when(show_icon, |d| d.child(icon_el(&fsops::lookup_icon(&["folder".to_string()]), true, 48., &t)))
                .child(msg)
                .into_any_element(),
        )
    }

    fn row_ctx(this: &FilesApp, pane_ix: usize, ix: usize, e: &Entry, drag: &Arc<Vec<PathBuf>>) -> RowCtx {
        let tab = &this.tabs[this.active];
        let pane = &tab.panes[pane_ix];
        let view = this.layout_for_pane(pane_ix);
        let (cell_w, cell_h) = if view == ViewMode::List {
            list_dims(this.cfg.list_icon, this.cfg.density)
        } else if view == ViewMode::Cards {
            cards_dims(this.cfg.grid_icon, this.cfg.density)
        } else {
            grid_dims_for(this.cfg.grid_icon, this.cfg.density, this.cfg.grid_sizes)
        };
        let icon_px = if matches!(view, ViewMode::Grid | ViewMode::Cards) { this.cfg.grid_icon as f32 } else { this.cfg.list_icon as f32 };
        let size_text = if e.is_dir && this.cfg.folder_sizes {
            this.folder_sizes
                .get(&e.path)
                .map(|b| fsops::format_size(*b).into())
                .unwrap_or_else(|| "…".into())
        } else if e.is_dir && this.cfg.folder_counts {
            this.folder_counts
                .get(&e.path)
                .map(|n| format!("{n} item{}", if *n == 1 { "" } else { "s" }).into())
                .unwrap_or_else(|| "…".into())
        } else {
            e.size_text.clone()
        };
        RowCtx {
            t: this.theme,
            pane_ix,
            selected: pane.is_selected_ix(ix),
            cursor: tab.active_pane == pane_ix && pane.cursor.as_ref() == Some(&e.path),
            cut: matches!(&this.clipboard, Some((p, true)) if p.contains(&e.path)),
            rename: match &this.edit {
                Some(Edit::Rename { path }) if *path == e.path => Some(this.edit_buf.clone()),
                _ => None,
            },
            edit_scroll: this.edit_scroll,
            drag: drag.clone(),
            searching: pane.search.is_some(),
            icon_px,
            row_h: list_dims(this.cfg.list_icon, this.cfg.density).1,
            cell_w,
            cell_h,
            density: this.cfg.density,
            thumbs: this.cfg.thumbnails && (!e.is_dir || this.cfg.folder_previews),
            single: this.cfg.single_click,
            show_date: this.pane_w >= 480.0,
            show_kind: this.pane_w >= 660.0,
            show_tags: this.cfg.tags,
            alpha: this.cfg.content_alpha(),
            size_text,
            display_name: fsops::display_name(&e.name, e.is_dir, this.cfg.show_extensions).into(),
            date_text: e.deleted.or(e.modified).map(|t| fsops::format_when(t, this.cfg.relative_dates)).unwrap_or_else(|| e.date_text.to_string()).into(),
            checkboxes: this.cfg.checkboxes,
            show_git: this.git.is_some(),
            git: this.git.as_ref().and_then(|g| g.status_for(&e.path)).map(Into::into),
            grid_sizes: this.cfg.grid_sizes,
            col_size: this.cfg.col_size as f32,
            col_date: this.cfg.col_date as f32,
            col_kind: kind_column_width(this.cfg.col_kind, pane.in_trash()) as f32,
        }
    }

    fn render_details(&mut self, pane_ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let arrow = |this: &Self, k: SortKey| {
            if this.cfg.sort_key == k {
                if this.cfg.sort_asc { " ▲" } else { " ▼" }
            } else {
                ""
            }
        };
        let cell = |id: &'static str, label: &'static str, k: SortKey, this: &Self, cx: &mut Context<Self>| {
            div()
                .id(id)
                .cursor_pointer()
                .text_color(rgb(t.dim))
                .hover(|s| s.text_color(rgb(t.text)))
                .whitespace_nowrap()
                .overflow_hidden()
                .truncate()
                .child(format!("{label}{}", arrow(this, k)))
                .on_click(cx.listener(move |this, _, _, cx| this.set_sort(k, cx)))
        };
        let (show_date, show_kind) = (self.pane_w >= 480.0, self.pane_w >= 660.0);
        let col_handle = |id: &'static str, which: u8, cx: &mut Context<Self>| {
            div()
                .id(id)
                .absolute()
                .right_0()
                .top_0()
                .h_full()
                .w(px(6.))
                .cursor_pointer()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                        this.begin_col_drag(which, f32::from(ev.position.x));
                        cx.stop_propagation();
                    }),
                )
        };
        let header = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_3()
            .h(px(30.))
            .px(px(self.cfg.density.tile_inset()))
            .flex_none()
            .border_b_1()
            .border_color(rgb(t.border))
            .when(self.cfg.checkboxes, |d| d.child(div().w(px(18.)).flex_none()))
            .child(div().w(px(self.cfg.list_icon as f32)).flex_none())
            .child(cell("h-name", "Name", SortKey::Name, self, cx).flex_1())
            .child(
                div()
                    .relative()
                    .w(px(self.cfg.col_size as f32))
                    .flex_none()
                    .child(cell("h-size", "Size", SortKey::Size, self, cx).w_full().flex().justify_end())
                    .child(col_handle("h-size-drag", 0, cx)),
            )
            .when(show_date, |d| {
                d.child(
                    div()
                        .relative()
                        .w(px(self.cfg.col_date as f32))
                        .flex_none()
                        .child(cell("h-date", if self.pane().in_trash() { "Date Deleted" } else { "Date Modified" }, SortKey::Modified, self, cx).w_full())
                        .child(col_handle("h-date-drag", 1, cx)),
                )
            })
            .when(show_kind, |d| {
                d.child(
                    div()
                        .relative()
                        .w(px(kind_column_width(self.cfg.col_kind, self.pane().in_trash()) as f32))
                        .flex_none()
                        .child(cell("h-kind", if self.pane().in_trash() { "Original Location" } else { "Type" }, SortKey::Kind, self, cx).w_full())
                        .child(col_handle("h-kind-drag", 2, cx)),
                )
            })
            .when(self.git.is_some(), |d| d.child(div().w(px(56.)).flex_none().text_color(rgb(t.dim)).child("Git")));

        self.ensure_visual(pane_ix, 1);
        let body = if let Some(msg) = self.empty_state(pane_ix) {
            msg
        } else {
            let count = self.tab().panes[pane_ix].visual.len();
            let scroll = self.tab().panes[pane_ix].scroll.clone();
            uniform_list(
                ("entries", pane_ix),
                count,
                cx.processor(move |this: &mut Self, range: Range<usize>, _w: &mut Window, cx: &mut Context<Self>| {
                    let drag = Arc::new(this.tabs[this.active].panes[pane_ix].selected_paths());
                    let t = this.theme;
                    let mut rows = Vec::new();
                    for rix in range {
                        match this.tabs[this.active].panes[pane_ix].visual.get(rix).cloned() {
                            Some(VisualRow::Header(label)) => rows.push(group_header(t, label).into_any_element()),
                            Some(VisualRow::Items(ixs)) => {
                                let Some(ix) = ixs.first().copied() else { continue };
                                let Some(e) = this.tabs[this.active].panes[pane_ix].entries.get(ix).cloned() else { continue };
                                let c = Self::row_ctx(this, pane_ix, ix, &e, &drag);
                                rows.push(details_row(ix, &e, &c, _w, cx).into_any_element());
                            }
                            None => {}
                        }
                    }
                    rows
                }),
            )
            .track_scroll(&scroll)
            .size_full()
            .into_any_element()
        };
        let sb = self.scrollbar(pane_ix, cx);
        let listing = div()
            .relative()
            .flex_1()
            .overflow_hidden()
            .on_children_prepainted({
                let entity = cx.entity();
                move |bounds, _, cx| {
                    if let Some(b) = bounds.first() {
                        entity.update(cx, |this, _| {
                            if this.listing_bounds.len() <= pane_ix {
                                this.listing_bounds.resize(pane_ix + 1, (0.0, 0.0, 0.0, 0.0));
                            }
                            this.listing_bounds[pane_ix] = (
                                f32::from(b.origin.x),
                                f32::from(b.origin.y),
                                f32::from(b.size.width),
                                f32::from(b.size.height),
                            );
                        });
                    }
                }
            })
            .child(listing_body(self.cfg.density, false, body))
            .children(sb)
            .children(self.band_overlay(pane_ix));
        div()
            .flex()
            .flex_col()
            .flex_1()
            .overflow_hidden()
            .child(header)
            .child(listing)
            .into_any_element()
    }

    fn render_grid(&mut self, pane_ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let cols = self.grid_cols.max(1);
        self.ensure_visual(pane_ix, cols);
        let body = if let Some(msg) = self.empty_state(pane_ix) {
            msg
        } else {
            let rows = self.tab().panes[pane_ix].visual.len();
            let scroll = self.tab().panes[pane_ix].scroll.clone();
            uniform_list(
                ("grid", pane_ix),
                rows,
                cx.processor(move |this: &mut Self, range: Range<usize>, _w: &mut Window, cx: &mut Context<Self>| {
                    let (_, cell_h) = grid_dims_for(this.cfg.grid_icon, this.cfg.density, this.cfg.grid_sizes);
                    let density = this.cfg.density;
                    let drag = Arc::new(this.tabs[this.active].panes[pane_ix].selected_paths());
                    let t = this.theme;
                    let mut out = Vec::new();
                    for r in range {
                        match this.tabs[this.active].panes[pane_ix].visual.get(r).cloned() {
                            Some(VisualRow::Header(label)) => out.push(group_header(t, label).into_any_element()),
                            Some(VisualRow::Items(ixs)) => {
                                let mut line = tile_row(density, cell_h);
                                for ix in ixs {
                                    let Some(e) = this.tabs[this.active].panes[pane_ix].entries.get(ix).cloned() else { continue };
                                    let c = Self::row_ctx(this, pane_ix, ix, &e, &drag);
                                    line = line.child(grid_cell(ix, &e, &c, _w, cx));
                                }
                                out.push(line.into_any_element());
                            }
                            None => {}
                        }
                    }
                    out
                }),
            )
            .track_scroll(&scroll)
            .size_full()
            .into_any_element()
        };
        self.listing_shell(pane_ix, listing_body(self.cfg.density, true, body), cx)
    }

    fn render_cards(&mut self, pane_ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let cols = self.grid_cols.max(1);
        self.ensure_visual(pane_ix, cols);
        let body = if let Some(msg) = self.empty_state(pane_ix) {
            msg
        } else {
            let rows = self.tab().panes[pane_ix].visual.len();
            let scroll = self.tab().panes[pane_ix].scroll.clone();
            uniform_list(
                ("cards", pane_ix),
                rows,
                cx.processor(move |this: &mut Self, range: Range<usize>, _w: &mut Window, cx: &mut Context<Self>| {
                    let (_, cell_h) = cards_dims(this.cfg.grid_icon, this.cfg.density);
                    let density = this.cfg.density;
                    let drag = Arc::new(this.tabs[this.active].panes[pane_ix].selected_paths());
                    let t = this.theme;
                    let mut out = Vec::new();
                    for r in range {
                        match this.tabs[this.active].panes[pane_ix].visual.get(r).cloned() {
                            Some(VisualRow::Header(label)) => out.push(group_header(t, label).into_any_element()),
                            Some(VisualRow::Items(ixs)) => {
                                let mut line = tile_row(density, cell_h);
                                for ix in ixs {
                                    let Some(e) = this.tabs[this.active].panes[pane_ix].entries.get(ix).cloned() else { continue };
                                    let c = Self::row_ctx(this, pane_ix, ix, &e, &drag);
                                    line = line.child(card_cell(ix, &e, &c, _w, cx));
                                }
                                out.push(line.into_any_element());
                            }
                            None => {}
                        }
                    }
                    out
                }),
            )
            .track_scroll(&scroll)
            .size_full()
            .into_any_element()
        };
        self.listing_shell(pane_ix, listing_body(self.cfg.density, true, body), cx)
    }

    fn render_list(&mut self, pane_ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let cols = self.grid_cols.max(1);
        self.ensure_visual(pane_ix, cols);
        let body = if let Some(msg) = self.empty_state(pane_ix) {
            msg
        } else {
            let rows = self.tab().panes[pane_ix].visual.len();
            let scroll = self.tab().panes[pane_ix].scroll.clone();
            uniform_list(
                ("list", pane_ix),
                rows,
                cx.processor(move |this: &mut Self, range: Range<usize>, _w: &mut Window, cx: &mut Context<Self>| {
                    let (_, row_h) = list_dims(this.cfg.list_icon, this.cfg.density);
                    let density = this.cfg.density;
                    let drag = Arc::new(this.tabs[this.active].panes[pane_ix].selected_paths());
                    let t = this.theme;
                    let mut out = Vec::new();
                    for r in range {
                        match this.tabs[this.active].panes[pane_ix].visual.get(r).cloned() {
                            Some(VisualRow::Header(label)) => out.push(group_header(t, label).into_any_element()),
                            Some(VisualRow::Items(ixs)) => {
                                let mut line = tile_row(density, row_h);
                                for ix in ixs {
                                    let Some(e) = this.tabs[this.active].panes[pane_ix].entries.get(ix).cloned() else { continue };
                                    let c = Self::row_ctx(this, pane_ix, ix, &e, &drag);
                                    line = line.child(list_cell(ix, &e, &c, _w, cx));
                                }
                                out.push(line.into_any_element());
                            }
                            None => {}
                        }
                    }
                    out
                }),
            )
            .track_scroll(&scroll)
            .size_full()
            .into_any_element()
        };
        self.listing_shell(pane_ix, listing_body(self.cfg.density, true, body), cx)
    }

    fn ensure_visual(&mut self, pane_ix: usize, cols: usize) {
        let group = self.cfg.group_by;
        if let Some(pane) = self.tabs.get_mut(self.active).and_then(|t| t.panes.get_mut(pane_ix)) {
            pane.list_cols = cols.max(1);
            pane.rebuild_visual(group, cols);
        }
    }

    fn listing_shell(&mut self, pane_ix: usize, body: AnyElement, cx: &mut Context<Self>) -> AnyElement {
        let sb = self.scrollbar(pane_ix, cx);
        let overlay = self.band_overlay(pane_ix);
        div()
            .relative()
            .flex_1()
            .overflow_hidden()
            .on_children_prepainted({
                let entity = cx.entity();
                move |bounds, _, cx| {
                    if let Some(b) = bounds.first() {
                        entity.update(cx, |this, _| {
                            if this.listing_bounds.len() <= pane_ix {
                                this.listing_bounds.resize(pane_ix + 1, (0.0, 0.0, 0.0, 0.0));
                            }
                            this.listing_bounds[pane_ix] = (
                                f32::from(b.origin.x),
                                f32::from(b.origin.y),
                                f32::from(b.size.width),
                                f32::from(b.size.height),
                            );
                        });
                    }
                }
            })
            .child(body)
            .children(sb)
            .children(overlay)
            .into_any_element()
    }

    fn band_overlay(&self, pane_ix: usize) -> Option<AnyElement> {
        let band = self.band.as_ref()?;
        if band.pane != pane_ix || !band.dragged {
            return None;
        }
        let (lx, ly, _, _) = *self.listing_bounds.get(pane_ix)?;
        let x = band.x0.min(band.x1) - lx;
        let y = band.y0.min(band.y1) - ly;
        let w = (band.x0 - band.x1).abs();
        let h = (band.y0 - band.y1).abs();
        Some(
            div()
                .absolute()
                .left(px(x))
                .top(px(y))
                .w(px(w))
                .h(px(h))
                .border_1()
                .border_color(rgb(self.theme.accent))
                .bg(rgba((self.theme.accent << 8) | 0x33))
                .into_any_element(),
        )
    }

    // ----- information panel --------------------------------------------------------------------

    pub fn render_preview(&mut self) -> Option<AnyElement> {
        if !self.cfg.preview {
            return None;
        }
        let t = self.theme;
        let p = self.preview.as_ref()?;
        let mut col = div()
            .id("preview")
            .flex()
            .flex_col()
            .flex_none()
            .w(px(PREVIEW_W))
            .gap_3()
            .p_4()
            .overflow_y_scroll()
            .bg(fill(t.bg, self.cfg.chrome_alpha()))
            .border_l_1()
            .border_color(rgb(t.border));
        col = col.child(if let Some(path) = &p.image {
            div()
                .flex()
                .justify_center()
                .child(img(path.clone()).max_w(px(PREVIEW_W - 32.)).max_h(px(240.)).object_fit(ObjectFit::Contain))
                .into_any_element()
        } else {
            div().flex().justify_center().py_4().child(icon_el(&p.icon, p.is_dir, 96., &t)).into_any_element()
        });
        col = col.child(div().text_lg().child(fsops::elide_middle(&p.title, 34)));
        for (k, v) in &p.rows {
            col = col.child(
                div()
                    .flex()
                    .flex_row()
                    .gap_2()
                    .child(div().w(px(70.)).flex_none().text_color(rgb(t.dim)).child(k.clone()))
                    .child(div().flex_1().truncate().child(v.clone())),
            );
        }
        if let Some(text) = &p.text {
            col = col.child(
                div()
                    .p_2()
                    .rounded_md()
                    .bg(fill(t.surface, self.cfg.content_alpha()))
                    .text_xs()
                    .font_family("monospace")
                    .overflow_hidden()
                    .child(text.clone()),
            );
        }
        let panel = col.into_any_element();
        Some(match self.motion(160) {
            Some(dur) => div()
                .flex_none()
                .child(panel)
                .with_animation(
                    "preview-in",
                    Animation::new(dur).with_easing(ease_out_quint()),
                    |el, d| el.opacity(d).ml(px(20.0 * (1.0 - d))),
                )
                .into_any_element(),
            None => panel,
        })
    }

    // ----- status bar (Dolphin style: counts, free space, zoom) ---------------------------------

    pub fn render_status(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let pane = self.pane();
        let sel = pane.selected_entries();
        let mut text = if let Some(s) = &self.status {
            s.to_string()
        } else if fsops::is_home_page(&pane.path) {
            fsops::start_page_label().to_string()
        } else if sel.is_empty() && self.cfg.status_counts {
            let dirs = pane.entries.iter().filter(|e| e.is_dir).count();
            let files = pane.entries.len() - dirs;
            let bytes: u64 = pane.entries.iter().filter(|e| !e.is_dir).map(|e| e.size).sum();
            let mut s = format!("{dirs} folder{}, {files} file{}", plural(dirs), plural(files));
            if files > 0 {
                s.push_str(&format!(" ({})", fsops::format_size(bytes)));
            }
            s
        } else if !sel.is_empty() && self.cfg.status_selection {
            let bytes: u64 = sel.iter().filter(|e| !e.is_dir).map(|e| e.size).sum();
            if sel.len() == 1 {
                format!("\"{}\" selected ({})", sel[0].name, if sel[0].is_dir { "folder".to_string() } else { fsops::format_size(bytes) })
            } else if bytes > 0 {
                format!("{} items selected ({})", sel.len(), fsops::format_size(bytes))
            } else {
                format!("{} items selected", sel.len())
            }
        } else {
            String::new()
        };
        if let Some(b) = &self.busy {
            if text.is_empty() {
                text = b.to_string();
            } else {
                text.push_str(&format!("   |   {b}"));
            }
        }
        if let Some(g) = &self.git {
            if g.dirty == 0 {
                text.push_str(&format!("   |   git {} · clean", g.branch));
            } else {
                text.push_str(&format!("   |   git {} · {} changed", g.branch, g.dirty));
            }
        }
        let free = if self.cfg.status_free && !self.sidebar_visible() {
            let space_path = if fsops::is_home_page(&pane.path) { PathBuf::from("/") } else { pane.path.clone() };
            fsops::free_space(&space_path)
                .map(|(f, _)| format!("{} free", fsops::format_size(f)))
                .unwrap_or_default()
        } else {
            String::new()
        };
        let size = if matches!(self.layout(), ViewMode::Grid | ViewMode::Cards) { self.cfg.grid_icon } else { self.cfg.list_icon };
        let zbtn = |id: &'static str, label: &'static str| {
            div()
                .id(id)
                .w(px(24.))
                .h(px(24.))
                .flex()
                .items_center()
                .justify_center()
                .rounded_md()
                .cursor_pointer()
                .hover(|s| s.bg(rgb(t.hover)))
                .child(label)
        };
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap_3()
            .h(px(34.))
            .px_3()
            .flex_none()
            .text_xs()
            .text_color(rgb(t.dim))
            .bg(fill(t.bg, self.cfg.chrome_alpha()))
            .border_t_1()
            .border_color(fill(t.border, self.cfg.chrome_alpha()))
            .child(div().flex_1().truncate().child(text))
            .child(div().flex_none().child(free))
            .child({
                let running = self.ops.iter().filter(|o| matches!(o.state, OpState::Running)).count();
                let activity = div()
                    .id("sc-toggle")
                    .flex_none()
                    .px_2()
                    .rounded_sm()
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(t.hover)))
                    .text_color(rgb(if running > 0 { t.accent } else { t.dim }))
                    .child(if running > 0 { format!("⟳ {running} running") } else { "Activity".to_string() })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.status_center = !this.status_center;
                        cx.notify();
                    }));
                if self.cfg.animations && running > 0 {
                    activity
                        .with_animation(
                            ("busy", 1usize),
                            Animation::new(Duration::from_millis(self.cfg.anim_speed.scale(1100)))
                                .repeat()
                                .with_easing(pulsating_between(0.45, 1.0)),
                            |el, d| el.opacity(d),
                        )
                        .into_any_element()
                } else {
                    activity.into_any_element()
                }
            })
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .flex_none()
                    .gap_1()
                    .child(zbtn("z-out", "−").on_click(cx.listener(|this, _, _, cx| this.zoom(-1, cx))))
                    .child(div().w(px(40.)).flex().justify_center().child(format!("{size} px")))
                    .child(zbtn("z-in", "+").on_click(cx.listener(|this, _, _, cx| this.zoom(1, cx)))),
            )
            .into_any_element()
    }
}

// ----------------------------------------------------------------------------------------------
// Rows and cells
// ----------------------------------------------------------------------------------------------

fn details_row(ix: usize, e: &Entry, c: &RowCtx, _window: &Window, cx: &mut Context<FilesApp>) -> Stateful<Div> {
    let t = c.t;
    let mut name = div().flex().flex_row().items_center().gap_2().flex_1().overflow_hidden();
    if let Some(buf) = &c.rename {
        name = name.child(
            div().flex_1().px_1().rounded_sm().bg(rgb(t.surface)).border_1().border_color(rgb(t.accent)).child(text_field(buf, &t, c.edit_scroll, cx)),
        );
    } else {
        name = name.child(div().truncate().child(c.display_name.clone()));
        if c.show_tags && !e.tags.is_empty() {
            name = name.child(tag_dots(&e.tags));
        }
        if c.searching && !e.subtitle.is_empty() {
            let folder = e.path.clone();
            name = name.child(
                div()
                    .id(("search-folder", c.pane_ix * 1_000_000_000 + ix))
                    .max_w(px(280.))
                    .truncate()
                    .text_xs()
                    .text_color(rgb(t.accent))
                    .cursor_pointer()
                    .child(e.subtitle.clone())
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.open_entry_folder(folder.clone(), cx);
                        cx.stop_propagation();
                    })),
            );
        }
    }
    let row = div()
        .id(("row", c.pane_ix * 1_000_000_000 + ix))
        .w_full()
        .flex()
        .flex_row()
        .items_center()
        .gap_3()
        .h(px(c.row_h))
        .px(px(c.density.tile_inset()))
        .border_1()
        .border_color(if c.cursor && !c.selected { rgb(t.accent) } else { fill(t.surface, c.alpha) })
        .when(c.selected, |d| d.bg(fill(t.selected, lift(c.alpha))).border_color(fill(t.selected, lift(c.alpha))))
        .when(!c.selected, |d| d.hover(|s| s.bg(fill(t.hover, lift(c.alpha)))))
        .when(c.cut || e.hidden, |d| d.opacity(0.5))
        .when(c.checkboxes, |d| d.child(select_box(ix, c, cx)))
        .child(entry_visual(e, c.icon_px, c.thumbs, &t))
        .child(name)
        .child(div().w(px(c.col_size)).flex_none().flex().justify_end().text_color(rgb(t.dim)).child(c.size_text.clone()))
        .when(c.show_date, |d| d.child(div().w(px(c.col_date)).flex_none().text_color(rgb(t.dim)).child(c.date_text.clone())))
        .when(c.show_kind, |d| {
            if e.origin.is_empty() {
                d.child(div().w(px(c.col_kind)).flex_none().truncate().text_color(rgb(t.dim)).child(e.kind.clone()))
            } else {
                let full = e.origin.clone();
                let units = ((c.col_kind - 8.0) / 7.2).floor().max(8.0) as usize;
                let shown = fsops::elide_path(&full, units);
                d.child(
                    div()
                        .id(("origin", c.pane_ix * 1_000_000_000 + ix))
                        .w(px(c.col_kind))
                        .flex_none()
                        .truncate()
                        .text_color(rgb(t.dim))
                        .tooltip(tip_text(full))
                        .child(shown),
                )
            }
        })
        .when(c.show_git, |d| {
            d.child(div().w(px(56.)).flex_none().text_xs().text_color(rgb(t.accent)).child(c.git.clone().unwrap_or_default()))
        });
    wire_entry(row, ix, e, c, cx)
}

fn select_box(ix: usize, c: &RowCtx, cx: &mut Context<FilesApp>) -> Stateful<Div> {
    let t = c.t;
    let pane_ix = c.pane_ix;
    let on = c.selected;
    div()
        .id(("chk", c.pane_ix * 1_000_000_000 + ix))
        .w(px(16.))
        .h(px(16.))
        .flex_none()
        .rounded_sm()
        .border_1()
        .border_color(rgb(if on { t.accent } else { t.border }))
        .when(on, |d| d.bg(rgb(t.accent)).text_color(rgb(on_accent(t.accent))))
        .flex()
        .items_center()
        .justify_center()
        .text_xs()
        .cursor_pointer()
        .when(on, |d| d.child("✓"))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                this.check_consumed = true;
                this.row_consumed = true;
                cx.stop_propagation();
            }),
        )
        .on_click(cx.listener(move |this, _, window, cx| {
            window.focus(&this.focus, cx);
            this.toggle_check(pane_ix, ix, cx);
            cx.stop_propagation();
        }))
}

fn grid_cell(ix: usize, e: &Entry, c: &RowCtx, _window: &Window, cx: &mut Context<FilesApp>) -> Stateful<Div> {
    let t = c.t;
    let label = if let Some(buf) = &c.rename {
        div().w_full().px_1().rounded_sm().bg(rgb(t.surface)).border_1().border_color(rgb(t.accent)).child(text_field(buf, &t, c.edit_scroll, cx))
    } else {
        // Two fixed lines (no wrapping, so nothing can spill out); the extension always stays visible.
        let pad = c.density.tile_pad();
        let label_h = c.density.grid_label_h();
        let line_h = label_h / 2.0;
        let per_line = ((c.cell_w - pad * 2.0 - 4.0) / 7.2).max(8.0) as usize;
        let (l1, l2) = fsops::split_two_lines(&c.display_name, per_line);
        let line = |text: String| div().w_full().h(px(line_h)).truncate().text_center().text_xs().line_height(px(line_h)).child(text);
        div().w_full().h(px(label_h)).overflow_hidden().flex().flex_col().child(line(l1)).when(!l2.is_empty(), |d| d.child(line(l2)))
    };
    let cell = div()
        .id(("cell", c.pane_ix * 1_000_000_000 + ix))
        .flex()
        .flex_col()
        .items_center()
        .gap(px(c.density.grid_icon_gap()))
        .w(px(c.cell_w))
        .h(px(c.cell_h - c.density.tile_gap()))
        .overflow_hidden()
        .p(px(c.density.tile_pad()))
        .rounded_md()
        .border_1()
        .border_color(if c.cursor && !c.selected { rgb(t.accent) } else { fill(t.surface, c.alpha) })
        .when(c.selected, |d| d.bg(fill(t.selected, lift(c.alpha))).border_color(fill(t.selected, lift(c.alpha))))
        .when(!c.selected, |d| d.hover(|s| s.bg(fill(t.hover, lift(c.alpha)))))
        .when(c.cut || e.hidden, |d| d.opacity(0.5))
        .when(c.checkboxes, |d| d.child(select_box(ix, c, cx)))
        .child(
            div()
                .h(px(c.icon_px))
                .flex()
                .items_center()
                .justify_center()
                .child(entry_visual(e, c.icon_px, c.thumbs, &t)),
        )
        .child(label)
        .when(c.searching && !e.subtitle.is_empty(), |d| {
            let folder = e.path.clone();
            d.child(
                div()
                    .id(("grid-folder", c.pane_ix * 1_000_000_000 + ix))
                    .w_full()
                    .truncate()
                    .text_center()
                    .text_xs()
                    .text_color(rgb(t.accent))
                    .cursor_pointer()
                    .child(e.subtitle.clone())
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.open_entry_folder(folder.clone(), cx);
                        cx.stop_propagation();
                    })),
            )
        })
        .when(c.grid_sizes, |d| {
            let size = if c.size_text.is_empty() {
                if e.is_dir { "Folder".to_string() } else { String::new() }
            } else {
                c.size_text.to_string()
            };
            d.child(div().w_full().truncate().text_center().text_xs().text_color(rgb(t.dim)).child(size))
        })
        .when(c.show_tags && !e.tags.is_empty(), |d| d.child(tag_dots(&e.tags)));
    wire_entry(cell, ix, e, c, cx)
}

fn card_cell(ix: usize, e: &Entry, c: &RowCtx, _window: &Window, cx: &mut Context<FilesApp>) -> Stateful<Div> {
    let t = c.t;
    let label = if let Some(buf) = &c.rename {
        div().w_full().px_1().rounded_sm().bg(rgb(t.surface)).border_1().border_color(rgb(t.accent)).child(text_field(buf, &t, c.edit_scroll, cx))
    } else {
        div().w_full().truncate().text_center().child(c.display_name.clone())
    };
    let meta: SharedString = if e.is_dir {
        e.kind.clone()
    } else {
        format!("{} · {}", e.kind, e.size_text).into()
    };
    let cell = div()
        .id(("card", c.pane_ix * 1_000_000_000 + ix))
        .flex()
        .flex_col()
        .items_center()
        .gap(px(c.density.grid_icon_gap()))
        .w(px(c.cell_w))
        .h(px(c.cell_h - c.density.tile_gap()))
        .overflow_hidden()
        .p(px(c.density.tile_pad()))
        .rounded_md()
        .border_1()
        .border_color(if c.cursor && !c.selected { rgb(t.accent) } else { fill(t.surface, c.alpha) })
        .when(c.selected, |d| d.bg(fill(t.selected, lift(c.alpha))).border_color(fill(t.selected, lift(c.alpha))))
        .when(!c.selected, |d| d.hover(|s| s.bg(fill(t.hover, lift(c.alpha)))))
        .when(c.cut || e.hidden, |d| d.opacity(0.5))
        .when(c.checkboxes, |d| d.child(select_box(ix, c, cx)))
        .child(
            div()
                .h(px(c.icon_px))
                .flex()
                .items_center()
                .justify_center()
                .child(entry_visual(e, c.icon_px, c.thumbs, &t)),
        )
        .child(label)
        .when(c.searching && !e.subtitle.is_empty(), |d| {
            let folder = e.path.clone();
            d.child(
                div()
                    .id(("card-folder", c.pane_ix * 1_000_000_000 + ix))
                    .w_full()
                    .truncate()
                    .text_center()
                    .text_xs()
                    .text_color(rgb(t.accent))
                    .cursor_pointer()
                    .child(e.subtitle.clone())
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.open_entry_folder(folder.clone(), cx);
                        cx.stop_propagation();
                    })),
            )
        })
        .child(div().w_full().truncate().text_center().text_xs().text_color(rgb(t.dim)).child(meta))
        .when(c.show_tags && !e.tags.is_empty(), |d| d.child(tag_dots(&e.tags)));
    wire_entry(cell, ix, e, c, cx)
}

fn list_cell(ix: usize, e: &Entry, c: &RowCtx, _window: &Window, cx: &mut Context<FilesApp>) -> Stateful<Div> {
    let t = c.t;
    let mut name = div().flex().flex_row().items_center().gap_2().flex_1().overflow_hidden();
    if let Some(buf) = &c.rename {
        name = name.child(
            div().flex_1().px_1().rounded_sm().bg(rgb(t.surface)).border_1().border_color(rgb(t.accent)).child(text_field(buf, &t, c.edit_scroll, cx)),
        );
    } else {
        name = name.child(div().truncate().child(c.display_name.clone()));
        if c.show_tags && !e.tags.is_empty() {
            name = name.child(tag_dots(&e.tags));
        }
        if c.searching && !e.subtitle.is_empty() {
            let folder = e.path.clone();
            name = name.child(
                div()
                    .id(("list-folder", c.pane_ix * 1_000_000_000 + ix))
                    .max_w(px(180.))
                    .truncate()
                    .text_xs()
                    .text_color(rgb(t.accent))
                    .cursor_pointer()
                    .child(e.subtitle.clone())
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.open_entry_folder(folder.clone(), cx);
                        cx.stop_propagation();
                    })),
            );
        }
    }
    let cell = div()
        .id(("list", c.pane_ix * 1_000_000_000 + ix))
        .flex()
        .flex_row()
        .items_center()
        .gap_2()
        .w(px(c.cell_w))
        .h(px(c.row_h - 2.0))
        .px(px(c.density.tile_pad()))
        .rounded_md()
        .border_1()
        .border_color(if c.cursor && !c.selected { rgb(t.accent) } else { fill(t.surface, c.alpha) })
        .when(c.selected, |d| d.bg(fill(t.selected, lift(c.alpha))).border_color(fill(t.selected, lift(c.alpha))))
        .when(!c.selected, |d| d.hover(|s| s.bg(fill(t.hover, lift(c.alpha)))))
        .when(c.cut || e.hidden, |d| d.opacity(0.5))
        .when(c.checkboxes, |d| d.child(select_box(ix, c, cx)))
        .child(entry_visual(e, c.icon_px, c.thumbs, &t))
        .child(name);
    wire_entry(cell, ix, e, c, cx)
}


// ----------------------------------------------------------------------------------------------
// Home page, columns layout, status center, command palette
// ----------------------------------------------------------------------------------------------

fn home_card(t: Theme, alpha: f32, id: (&'static str, usize), icon: AnyElement, title: SharedString, sub: SharedString) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_row()
        .items_center()
        .gap_3()
        .w(px(230.))
        .h(px(64.))
        .px_3()
        .rounded_lg()
        .cursor_pointer()
        .bg(fill(mix(t.surface, t.text, 0.05), alpha))
        .border_1()
        .border_color(rgb(t.border))
        .hover(|s| s.bg(fill(t.hover, lift(alpha))))
        .child(icon)
        .child(
            div()
                .flex_1()
                .overflow_hidden()
                .flex()
                .flex_col()
                .child(div().truncate().child(title))
                .child(div().truncate().text_xs().text_color(rgb(t.dim)).child(sub)),
        )
}

impl FilesApp {
    pub fn render_home(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let heading = |s: &'static str| div().text_lg().pb_2().child(s);

        let mut quick = div().flex().flex_row().flex_wrap().gap_3();
        for (i, path) in self.cfg.pins.clone().into_iter().enumerate() {
            let name: SharedString = if path == fsops::home_dir() {
                fsops::personal_folder_label().into()
            } else {
                path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "/".into()).into()
            };
            let icon = icon_el(&fsops::lookup_icon(&place_icon_names(&path)), true, 32., &t);
            let (p1, p2) = (path.clone(), path.clone());
            quick = quick.child(
                home_card(t, self.cfg.content_alpha(), ("qa", i), icon, name, path.display().to_string().into())
                    .on_click(cx.listener(move |this, _, _, cx| this.navigate(p1.clone(), cx)))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                            let items = this.sidebar_menu_items(p2.clone());
                            this.open_menu(items, ev.position, cx);
                        }),
                    ),
            );
        }

        let mut drives = div().flex().flex_row().flex_wrap().gap_3();
        let home_drives: Vec<_> = if self.cfg.show_devices {
            self.drives.iter().filter(|d| self.cfg.show_network || !d.remote).cloned().collect()
        } else {
            Vec::new()
        };
        for (i, d) in home_drives.into_iter().enumerate() {
            let used = 1.0 - d.free as f32 / d.total.max(1) as f32;
            let icon = icon_el(
                &fsops::lookup_icon(&[drive_icon_name(&d).to_string(), "smartphone".to_string(), "kdeconnect".to_string(), "drive-harddisk".to_string(), "folder".to_string()]),
                true,
                32.,
                &t,
            );
            let (d_click, d_menu) = (d.clone(), d.clone());
            let mut card = div()
                .id(("hd", i))
                .flex()
                .flex_col()
                .gap_2()
                .w(px(230.))
                .p_3()
                .rounded_lg()
                .cursor_pointer()
                .bg(fill(mix(t.surface, t.text, 0.05), self.cfg.content_alpha()))
                .border_1()
                .border_color(rgb(t.border))
                .hover(|s| s.bg(fill(t.hover, lift(self.cfg.content_alpha()))))
                .child(div().flex().flex_row().items_center().gap_3().child(icon).child(div().flex_1().truncate().child(d.name.clone())));
            if d.mounted && d.total > 0 {
                card = card.child(usage_bar(&t, ("hfill", i), used)).child(div().text_xs().text_color(rgb(t.dim)).child(format!(
                    "{} free of {}",
                    fsops::format_size(d.free),
                    fsops::format_size(d.total)
                )));
            } else if !d.mounted {
                card = card.child(div().text_xs().text_color(rgb(t.dim)).child(format!("Not mounted - click to mount ({})", fsops::format_size(d.total))));
            }
            drives = drives.child(
                card.on_click(cx.listener(move |this, _, _, cx| this.open_drive(d_click.clone(), cx)))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                            let items = this.device_menu_items(&d_menu);
                            this.open_menu(items, ev.position, cx);
                        }),
                    ),
            );
        }

        let mut tags = div().flex().flex_row().flex_wrap().gap_2();
        if self.cfg.tags {
            for (i, name) in self.all_tag_names().into_iter().enumerate() {
                let color = fsops::tag_color(&name);
                tags = tags.child(
                    div()
                        .id(("tagchip", i))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .px_3()
                        .py_1()
                        .rounded_full()
                        .cursor_pointer()
                        .bg(fill(mix(t.surface, t.text, 0.05), self.cfg.content_alpha()))
                        .border_1()
                        .border_color(rgb(t.border))
                        .hover(|s| s.bg(fill(t.hover, lift(self.cfg.content_alpha()))))
                        .child(div().w(px(10.)).h(px(10.)).rounded_full().bg(rgb(color)))
                        .child(SharedString::from(name.clone()))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.start_search(fsops::SearchKind::Tag(name.clone()), format!("Files tagged {name}"), cx);
                        })),
                );
            }
        }

        let mut recent = div().flex().flex_col().gap_px();
        if self.recent.is_empty() {
            recent = recent.child(div().text_color(rgb(t.dim)).child("Files you open will show up here."));
        }
        for (i, e) in self.recent.iter().enumerate() {
            recent = recent.child(
                div()
                    .id(("rec", i))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_3()
                    .h(px(36.))
                    .px_3()
                    .rounded_md()
                    .cursor_pointer()
                    .hover(|s| s.bg(fill(t.hover, lift(self.cfg.content_alpha()))))
                    .child(entry_visual(e, 22., self.cfg.thumbnails && (!e.is_dir || self.cfg.folder_previews), &t))
                    .child(div().flex_none().w(px(260.)).truncate().child(fsops::display_name(&e.name, e.is_dir, self.cfg.show_extensions)))
                    .child(div().flex_1().truncate().text_xs().text_color(rgb(t.dim)).child(e.subtitle.clone()))
                    .child(div().flex_none().text_xs().text_color(rgb(t.dim)).child(
                        e.modified.map(|t| fsops::format_when(t, self.cfg.relative_dates)).unwrap_or_else(|| e.date_text.to_string()),
                    ))
                    .on_click(cx.listener(move |this, _, _, cx| this.open_recent(i, cx))),
            );
        }

        let mut home = div()
            .id("home")
            .flex_1()
            .overflow_y_scroll()
            .p_6()
            .flex()
            .flex_col()
            .gap_6();
        if self.cfg.show_quick {
            home = home.child(div().child(heading("Quick access")).child(quick));
        }
        if self.cfg.show_devices {
            home = home.child(div().child(heading("Drives")).child(drives));
        }
        if self.cfg.tags {
            home = home.child(div().child(heading("Tags")).child(tags));
        }
        let home = if self.cfg.show_recent {
            home.child(div().child(heading("Recent files")).child(recent))
        } else {
            home
        };
        match self.motion(180) {
            Some(dur) => home
                .with_animation(
                    "home-in",
                    Animation::new(dur).with_easing(ease_out_quint()),
                    |el, d| el.opacity(d).mt(px(22.0 * (1.0 - d))),
                )
                .into_any_element(),
            None => home.into_any_element(),
        }
    }

    fn ensure_col(&mut self, dir: &PathBuf) {
        if self.col_cache.contains_key(dir) {
            return;
        }
        let o = self.opts();
        let mut e = fsops::read_dir(dir, o.show_hidden, o.show_tags).unwrap_or_default();
        fsops::sort(&mut e, o.sort_key, o.sort_asc, o.folders_first, o.hidden_last);
        self.col_cache.insert(dir.clone(), e);
    }

    pub fn render_columns(&mut self, pane_ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let path = self.tab().panes[pane_ix].path.clone();
        let mut chain: Vec<PathBuf> =
            path.ancestors().filter(|a| !a.as_os_str().is_empty()).map(Path::to_path_buf).collect();
        chain.reverse();
        let max_cols = (((self.pane_w - 8.0) / COL_W).floor() as usize).max(1);
        let visible: Vec<PathBuf> = chain[chain.len().saturating_sub(max_cols)..].to_vec();
        let n = visible.len();
        for d in &visible[..n.saturating_sub(1)] {
            self.ensure_col(d);
        }
        let mut row = div().flex().flex_row().flex_1().overflow_hidden();
        for (k, dir) in visible.iter().enumerate() {
            let last = k + 1 == n;
            let base = div().flex().flex_col().h_full().border_r_1().border_color(rgb(t.border)).overflow_hidden();
            let col = if last {
                if let Some(msg) = self.empty_state(pane_ix) {
                    base.flex_1().child(msg)
                } else {
                    let count = self.tab().panes[pane_ix].entries.len();
                    let scroll = self.tab().panes[pane_ix].scroll.clone();
                    base.flex_1().child(
                        uniform_list(
                            ("colcur", pane_ix),
                            count,
                            cx.processor(move |this: &mut Self, range: Range<usize>, _w: &mut Window, cx: &mut Context<Self>| {
                                let drag = Arc::new(this.tabs[this.active].panes[pane_ix].selected_paths());
                                let mut rows = Vec::new();
                                for ix in range {
                                    let Some(e) = this.tabs[this.active].panes[pane_ix].entries.get(ix).cloned() else {
                                        continue;
                                    };
                                    let c = Self::row_ctx(this, pane_ix, ix, &e, &drag);
                                    rows.push(column_row(ix, &e, &c, _w, cx));
                                }
                                rows
                            }),
                        )
                        .track_scroll(&scroll)
                        .size_full(),
                    )
                }
            } else {
                let (dir2, child) = (dir.clone(), visible[k + 1].clone());
                let count = self.col_cache.get(dir).map(Vec::len).unwrap_or(0);
                base.w(px(COL_W)).flex_none().child(
                    uniform_list(
                        ("col", pane_ix * 100 + k),
                        count,
                        cx.processor(move |this: &mut Self, range: Range<usize>, _w: &mut Window, cx: &mut Context<Self>| {
                            let t = this.theme;
                            let entries: Vec<Entry> = this
                                .col_cache
                                .get(&dir2)
                                .map(|v| v[range.start.min(v.len())..range.end.min(v.len())].to_vec())
                                .unwrap_or_default();
                            let thumbs = this.cfg.thumbnails;
                            let folder_previews = this.cfg.folder_previews;
                            let mut rows = Vec::new();
                            for (off, e) in entries.into_iter().enumerate() {
                                let ix = range.start + off;
                                let on_path = e.path == child;
                                let (p, d) = (e.path.clone(), dir2.clone());
                                let is_dir = e.is_dir;
                                rows.push(
                                    div()
                                        .id(("colrow", (pane_ix * 100 + k) * 1_000_000 + ix))
                                        .w_full()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap_2()
                                        .h(px((18.0 + this.cfg.density.row_extra() + 4.0).max(this.cfg.density.min_row() + 4.0)))
                                        .px(px(this.cfg.density.tile_inset()))
                                        .cursor_pointer()
                                        .when(on_path, |x| x.bg(fill(t.selected, lift(this.cfg.content_alpha()))))
                                        .when(!on_path, |x| x.hover(|s| s.bg(fill(t.hover, lift(this.cfg.content_alpha())))))
                                        .child(entry_visual(&e, 18., thumbs && (!e.is_dir || folder_previews), &t))
                                        .child(div().flex_1().truncate().child(fsops::display_name(&e.name, e.is_dir, this.cfg.show_extensions)))
                                        .when(is_dir, |x| x.child(div().flex_none().text_color(rgb(t.dim)).child("›")))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            if is_dir {
                                                this.navigate(p.clone(), cx);
                                            } else {
                                                this.navigate(d.clone(), cx);
                                                this.pane_mut().select_paths(&[p.clone()]);
                                                this.changed(cx);
                                            }
                                        })),
                                );
                            }
                            rows
                        }),
                    )
                    .size_full(),
                )
            };
            row = row.child(col);
        }
        row.into_any_element()
    }

    pub fn render_status_center(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.status_center {
            return None;
        }
        let t = self.theme;
        let mut card = div()
            .id("sc-card")
            .absolute()
            .right(px(12.))
            .bottom(px(36.))
            .w(px(380.))
            .p_3()
            .flex()
            .flex_col()
            .gap_2()
            .rounded_lg()
            .bg(fill(t.menu, self.cfg.menu_alpha()))
            .border_1()
            .border_color(rgb(t.border))
            .shadow_lg()
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .child(div().flex_1().child("Status center"))
                    .child(
                        div()
                            .id("sc-clear")
                            .px_2()
                            .rounded_sm()
                            .text_xs()
                            .cursor_pointer()
                            .text_color(rgb(t.dim))
                            .hover(|s| s.bg(rgb(t.hover)))
                            .child("Clear completed")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.ops.retain(|o| matches!(o.state, OpState::Running));
                                cx.notify();
                            })),
                    ),
            );
        if self.ops.is_empty() {
            card = card.child(div().text_xs().text_color(rgb(t.dim)).child("No recent activity."));
        }
        for o in self.ops.iter().rev().take(6) {
            let id = o.id;
            let running = matches!(o.state, OpState::Running);
            let frac = o.progress.as_ref().map(|p| p.fraction());
            let status: String = match &o.state {
                OpState::Running => match &o.progress {
                    Some(p) => p.status_line(),
                    None => "Working…".into(),
                },
                OpState::Done => "Completed".into(),
                OpState::Failed(e) => format!("Failed: {e}"),
                OpState::Cancelled => "Cancelled".into(),
            };
            let bar_color = match &o.state {
                OpState::Failed(_) => 0xe5534b,
                OpState::Cancelled => t.dim,
                _ => t.accent,
            };
            let fill = match (&o.state, frac) {
                (OpState::Running, Some(f)) => f.clamp(0.02, 1.0),
                (OpState::Running, None) => 0.35,
                _ => 1.0,
            };
            card = card.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .overflow_hidden()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(div().truncate().child(o.title.clone()))
                            .child(div().h(px(4.)).rounded_full().bg(rgb(t.border)).child(
                                div().h_full().rounded_full().bg(rgb(bar_color)).with_spring(
                                    ("opfill", id as usize),
                                    SpringAnimation::new(SpringConfig::new(220.0, 26.0, 1.0)).to(fill),
                                    |el, v| el.w(relative(v)),
                                ),
                            ))
                            .child(div().truncate().text_xs().text_color(rgb(t.dim)).child(status)),
                    )
                    .child(if running {
                        if o.progress.is_some() {
                            let paused = o.progress.as_ref().is_some_and(|p| p.paused());
                            div()
                                .id(("op-controls", id as usize))
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap_1()
                                .child(
                                    div()
                                        .id(("op-pause", id as usize))
                                        .px_2()
                                        .rounded_sm()
                                        .cursor_pointer()
                                        .hover(|s| s.bg(rgb(t.hover)))
                                        .child(if paused { "Resume" } else { "Pause" })
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.toggle_pause_op(id);
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    div()
                                        .id(("op-cancel", id as usize))
                                        .px_2()
                                        .rounded_sm()
                                        .cursor_pointer()
                                        .hover(|s| s.bg(rgb(t.hover)))
                                        .child("Cancel")
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.cancel_op(id);
                                            cx.notify();
                                        })),
                                )
                        } else {
                            div().id(("op-wait", id as usize))
                        }
                    } else {
                        div()
                            .id(("op-x", id as usize))
                            .px_2()
                            .rounded_sm()
                            .cursor_pointer()
                            .text_color(rgb(t.dim))
                            .hover(|s| s.bg(rgb(t.hover)))
                            .child("×")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.ops.retain(|o| o.id != id);
                                cx.notify();
                            }))
                    }),
            );
        }
        Some(
            deferred(match self.motion(180) {
                Some(dur) => card
                    .with_animation(
                        "sc-anim",
                        Animation::new(dur).with_easing(ease_out_quint()),
                        |el, d| el.opacity(d).bottom(px(36.0 - 28.0 * (1.0 - d))),
                    )
                    .into_any_element(),
                None => card.into_any_element(),
            })
            .with_priority(5)
            .into_any_element(),
        )
    }

    pub fn render_recent_dirs(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !matches!(self.edit, Some(Edit::Address)) {
            return None;
        }
        let typed = self.edit_buf.text.trim();
        if typed.starts_with('>') || typed.starts_with('?') || typed.contains("://") {
            return None;
        }
        let needle = typed.to_lowercase();
        let current = self.pane().display_path().display().to_string();
        let show_all = needle.is_empty() || typed == current;
        let dirs: Vec<PathBuf> = self
            .cfg
            .recent_dirs
            .iter()
            .filter(|p| p.is_dir())
            .filter(|p| show_all || p.display().to_string().to_lowercase().contains(&needle))
            .take(8)
            .cloned()
            .collect();
        if dirs.is_empty() {
            return None;
        }
        let t = self.theme;
        let mut top = 52.0;
        if !(self.cfg.hide_single_tab && self.tabs.len() < 2) {
            top += 44.0;
        }
        let mut list = div()
            .id("recent-dirs")
            .absolute()
            .top(px(top))
            .left(px(88.))
            .w(px((self.vw - 120.0).clamp(280.0, 560.0)))
            .flex()
            .flex_col()
            .p_1()
            .rounded_lg()
            .bg(fill(t.menu, self.cfg.menu_alpha()))
            .border_1()
            .border_color(rgb(t.border))
            .shadow_lg()
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
        list = list.child(div().px_3().py_1().text_xs().text_color(rgb(t.dim)).child("Recent folders"));
        for (i, path) in dirs.into_iter().enumerate() {
            let label = path.display().to_string();
            let go = path.clone();
            list = list.child(
                div()
                    .id(("recent-dir", i))
                    .flex()
                    .flex_row()
                    .items_center()
                    .h(px(30.))
                    .px_3()
                    .rounded_md()
                    .cursor_pointer()
                    .hover(|s| s.bg(fill(t.hover, lift(self.cfg.menu_alpha()))))
                    .child(div().flex_1().truncate().child(SharedString::from(label)))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.edit = None;
                        this.navigate(go.clone(), cx);
                        window.focus(&this.focus, cx);
                    })),
            );
        }
        Some(deferred(list).with_priority(20).into_any_element())
    }

    pub fn render_palette(&mut self, _window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let omnibar_cmds = matches!(self.edit, Some(Edit::Address)) && self.edit_buf.text.trim_start().starts_with('>');
        if !matches!(self.edit, Some(Edit::Palette)) && !omnibar_cmds {
            return None;
        }
        if omnibar_cmds && self.palette_cmds.is_empty() {
            self.palette_cmds = crate::extras::palette_commands(&self.cfg);
        }
        let t = self.theme;
        let matches = self.palette_matches();
        let mut list = div().flex().flex_col().p_1();
        if matches.is_empty() {
            list = list.child(div().px_3().py_2().text_color(rgb(t.dim)).child("No matching commands"));
        }
        for (r, &ix) in matches.iter().enumerate() {
            let cmd = &self.palette_cmds[ix];
            let selected = r == self.palette_sel;
            list = list.child(
                div()
                    .id(("pal", r))
                    .flex()
                    .flex_row()
                    .items_center()
                    .h(px(30.))
                    .px_3()
                    .rounded_md()
                    .cursor_pointer()
                    .when(selected, |d| d.bg(fill(t.selected, lift(self.cfg.menu_alpha()))))
                    .when(!selected, |d| d.hover(|s| s.bg(fill(t.hover, lift(self.cfg.menu_alpha())))))
                    .child(div().flex_1().truncate().child(cmd.label.clone()))
                    .child(div().flex_none().text_xs().text_color(rgb(t.dim)).child(cmd.shortcut))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.palette_sel = r;
                        this.edit = None;
                        this.run_palette_selected(cx);
                    })),
            );
        }
        let card = div()
            .w(px(560.))
            .flex()
            .flex_col()
            .rounded_lg()
            .bg(fill(t.menu, self.cfg.menu_alpha()))
            .border_1()
            .border_color(rgb(t.border))
            .shadow_lg()
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .px_4()
                    .h(px(44.))
                    .border_b_1()
                    .border_color(rgb(t.border))
                    .children(icon_named("system-run", 18., t.text))
                    .child(div().flex_1().child(text_field(&self.edit_buf, &t, self.edit_scroll, cx))),
            )
            .child(list);
        Some(
            deferred(
                div()
                    .id("pal-backdrop")
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .flex()
                    .flex_col()
                    .items_center()
                    .pt(px(90.))
                    .bg(rgba(0x00000066))
                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.cancel_edit(cx)))
                    .child(match self.motion(150) {
                        Some(dur) => card
                            .with_animation(
                                "pal-card",
                                Animation::new(dur).with_easing(ease_out_quint()),
                                |el, d| el.mt(px(-24.0 * (1.0 - d))).opacity(d),
                            )
                            .into_any_element(),
                        None => card.into_any_element(),
                    }),
            )
            .with_priority(30)
            .into_any_element(),
        )
    }
}

fn column_row(ix: usize, e: &Entry, c: &RowCtx, _window: &Window, cx: &mut Context<FilesApp>) -> Stateful<Div> {
    let t = c.t;
    let name = if let Some(buf) = &c.rename {
        div().flex_1().px_1().rounded_sm().bg(rgb(t.surface)).border_1().border_color(rgb(t.accent)).child(text_field(buf, &t, c.edit_scroll, cx))
    } else {
        let mut n = div().flex().flex_row().items_center().gap_2().flex_1().overflow_hidden().child(div().truncate().child(c.display_name.clone()));
        if c.searching && !e.subtitle.is_empty() {
            let folder = e.path.clone();
            n = n.child(
                div()
                    .id(("col-folder", c.pane_ix * 1_000_000_000 + ix))
                    .max_w(px(120.))
                    .truncate()
                    .text_xs()
                    .text_color(rgb(t.accent))
                    .cursor_pointer()
                    .child(e.subtitle.clone())
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.open_entry_folder(folder.clone(), cx);
                        cx.stop_propagation();
                    })),
            );
        }
        n
    };
    let row = div()
        .id(("colcur-row", c.pane_ix * 1_000_000_000 + ix))
        .w_full()
        .flex()
        .flex_row()
        .items_center()
        .gap_2()
        .h(px(c.row_h))
        .px(px(c.density.tile_inset()))
        .when(c.selected, |d| d.bg(fill(t.selected, lift(c.alpha))))
        .when(!c.selected, |d| d.hover(|s| s.bg(fill(t.hover, lift(c.alpha)))))
        .when(c.cut || e.hidden, |d| d.opacity(0.5))
        .when(c.checkboxes, |d| d.child(select_box(ix, c, cx)))
        .child(entry_visual(e, 18., c.thumbs, &t))
        .child(name)
        .when(c.show_tags && !e.tags.is_empty(), |d| d.child(tag_dots(&e.tags)))
        .when(e.is_dir, |d| d.child(div().flex_none().text_color(rgb(t.dim)).child("›")));
    wire_entry(row, ix, e, c, cx)
}


fn drive_icon_name(d: &fsops::Drive) -> &'static str {
    if d.device.as_deref().is_some_and(|s| s.starts_with("kdeconnect:")) || (d.removable && d.device.is_none()) {
        "phone"
    } else if d.remote {
        "folder-remote"
    } else if d.removable {
        "drive-removable-media-usb"
    } else {
        "drive-harddisk"
    }
}

/// Usage bar whose fill glides to its new value when free space changes.
fn usage_bar(t: &Theme, id: (&'static str, usize), used: f32) -> Div {
    div().h(px(4.)).rounded_full().bg(rgb(t.border)).child(
        div()
            .h_full()
            .rounded_full()
            .bg(rgb(if used > 0.9 { 0xe5534b } else { t.accent }))
            .with_spring(
                id,
                SpringAnimation::new(SpringConfig::new(170.0, 24.0, 1.0)).to(used.clamp(0.02, 1.0)),
                |el, v| el.w(relative(v)),
            ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_preview_slots_stay_inside_the_folder_body() {
        let size = 128.0;
        let left = size * FOLDER_BODY_LEFT;
        let top = size * FOLDER_BODY_TOP;
        let right = size * FOLDER_BODY_RIGHT;
        let bottom = size * FOLDER_BODY_BOTTOM;
        for count in 1..=4 {
            let slots = folder_preview_slots(count, size);
            assert_eq!(slots.len(), count.min(4));
            for slot in slots {
                assert!(slot.left + 0.01 >= left, "count {count} left {}", slot.left);
                assert!(slot.top + 0.01 >= top, "count {count} top {}", slot.top);
                assert!(slot.left + slot.w <= right + 0.01, "count {count} right {}", slot.left + slot.w);
                assert!(slot.top + slot.h <= bottom + 0.01, "count {count} bottom {}", slot.top + slot.h);
            }
        }
    }
}
