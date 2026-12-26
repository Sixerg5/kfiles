//! Newer behaviour: thumbnails queue, menu keyboard navigation, drop popup, Open With,
//! zoom, type-ahead, folders tree, settings side effects.

use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use gpui::{Context, Modifiers, Pixels, Point, ScrollStrategy, SharedString, point, px};

use crate::app::{FilesApp, plural};
use crate::dbg_log;
use crate::fsops::{self, Undo};
use crate::model::*;
use crate::theme::Theme;

/// Next type-ahead hit. `from_next` skips the current item so a repeated letter cycles.
pub fn type_ahead_find(names: &[String], cursor: Option<usize>, query: &str, from_next: bool) -> Option<usize> {
    let n = names.len();
    if n == 0 || query.is_empty() {
        return None;
    }
    let start = match cursor {
        Some(c) if from_next => c.saturating_add(1),
        Some(c) => c,
        None => 0,
    };
    (0..n).map(|i| (start + i) % n).find(|&i| names[i].starts_with(query))
}

/// Printable character for type-ahead. Falls back to the key name when `key_char` is missing.
pub fn typed_printable(key: &str, key_char: Option<&str>, shift: bool) -> Option<String> {
    let raw = if let Some(ch) = key_char.filter(|c| !c.is_empty()) {
        ch.to_string()
    } else if key.chars().count() == 1 {
        if shift { key.to_uppercase() } else { key.to_string() }
    } else {
        return None;
    };
    if raw.chars().all(|c| !c.is_control()) && raw != " " {
        Some(raw)
    } else {
        None
    }
}

pub fn fuzzy_score(query: &str, text: &str) -> Option<i32> {
    let (q, t) = (query.to_lowercase(), text.to_lowercase());
    if q.is_empty() {
        return Some(0);
    }
    if let Some(at) = t.find(&q) {
        return Some(1000 - at as i32 - t.len() as i32);
    }
    // subsequence match
    let mut it = t.chars();
    let mut score = 0;
    for c in q.chars() {
        let mut gap = 0;
        loop {
            match it.next() {
                Some(x) if x == c => break,
                Some(_) => gap += 1,
                None => return None,
            }
        }
        score -= gap;
    }
    Some(score)
}

pub fn palette_commands(cfg: &Config) -> Vec<PaletteCommand> {
    let c = |l: &str, s: &'static str, a: MenuAction| PaletteCommand { label: l.to_string().into(), shortcut: s, action: a };
    let mut cmds = vec![
        c("Go to Computer", "", MenuAction::HomePage),
        c("Go back", "Alt+Left", MenuAction::GoBack),
        c("Go forward", "Alt+Right", MenuAction::GoForward),
        c("Go up", "Alt+Up", MenuAction::GoUp),
        c("Open Trash", "", MenuAction::OpenPath(fsops::trash_files_dir())),
        c("Open home folder", "", MenuAction::OpenPath(fsops::home_dir())),
        c("New tab", "Ctrl+T", MenuAction::NewTab),
        c("Close tab", "Ctrl+W", MenuAction::CloseTab),
        c("Reopen closed tab", "Ctrl+Shift+T", MenuAction::ReopenTab),
        c("Create folder", "Ctrl+Shift+N", MenuAction::NewFolder),
        c("Create text file", "", MenuAction::NewText),
        c("Create empty file", "Ctrl+Alt+N", MenuAction::NewFile),
        c("Cut", "Ctrl+X", MenuAction::Cut),
        c("Copy", "Ctrl+C", MenuAction::Copy),
        c("Paste", "Ctrl+V", MenuAction::Paste),
        c("Rename", "F2", MenuAction::Rename),
        c("Move to Trash", "Del", MenuAction::Trash),
        c("Delete permanently", "Shift+Del", MenuAction::DeletePermanent),
        c("Undo", "Ctrl+Z", MenuAction::Undo),
        c("Select all", "Ctrl+A", MenuAction::SelectAll),
        c("Copy path", "Ctrl+Shift+C", MenuAction::CopyPath),
        c("Properties", "Alt+Enter", MenuAction::Properties),
        c("Compress to ZIP", "", MenuAction::CompressAs("zip")),
        c("Compress to Tar", "", MenuAction::CompressAs("tar")),
        c("Compress to Tar.gz", "", MenuAction::CompressAs("tgz")),
        c("Compress to 7z", "", MenuAction::CompressAs("7z")),
        c("Extract here", "", MenuAction::Extract),
        c("Smart extract", "Ctrl+Shift+E", MenuAction::SmartExtract),
        c("Rotate image left", "", MenuAction::RotateLeft),
        c("Rotate image right", "", MenuAction::RotateRight),
        c("Set as wallpaper", "", MenuAction::SetWallpaper),
        c("Refresh", "F5", MenuAction::Refresh),
        c("Layout: Details", "Ctrl+1", MenuAction::SetView(ViewMode::Details)),
        c("Layout: Grid", "Ctrl+2", MenuAction::SetView(ViewMode::Grid)),
        c("Layout: Columns", "Ctrl+3", MenuAction::SetView(ViewMode::Columns)),
        c("Layout: List", "Ctrl+4", MenuAction::SetView(ViewMode::List)),
        c("Layout: Cards", "Ctrl+5", MenuAction::SetView(ViewMode::Cards)),
        c("Layout: Adaptive", "Ctrl+6", MenuAction::SetView(ViewMode::Adaptive)),
        c("Group by name", "", MenuAction::GroupBy(GroupBy::Name)),
        c("Group by date modified", "", MenuAction::GroupBy(GroupBy::Modified)),
        c("Group by type", "", MenuAction::GroupBy(GroupBy::Kind)),
        c("Don't group", "", MenuAction::GroupBy(GroupBy::None)),
        c("Search file contents", "Ctrl+Shift+F", MenuAction::SearchContents),
        c("Bulk rename", "F2", MenuAction::BulkRename),
        c("Sort by name", "", MenuAction::SortBy(fsops::SortKey::Name)),
        c("Sort by date modified", "", MenuAction::SortBy(fsops::SortKey::Modified)),
        c("Sort by created", "", MenuAction::SortBy(fsops::SortKey::Created)),
        c("Sort by accessed", "", MenuAction::SortBy(fsops::SortKey::Accessed)),
        c("Sort by size", "", MenuAction::SortBy(fsops::SortKey::Size)),
        c("Sort by type", "", MenuAction::SortBy(fsops::SortKey::Kind)),
        c("Sort by rating", "", MenuAction::SortBy(fsops::SortKey::Rating)),
        c("Sort by tags", "", MenuAction::SortBy(fsops::SortKey::Tags)),
        c("Sort by comment", "", MenuAction::SortBy(fsops::SortKey::Comment)),
        c("Toggle hidden files", "Ctrl+H", MenuAction::ToggleHidden),
        c("Toggle information panel", "F11", MenuAction::TogglePreview),
        c("Toggle dual pane", "F3", MenuAction::ToggleDual),
        c("Toggle folders panel", "F7", MenuAction::ToggleFoldersPanel),
        c("Show status center", "", MenuAction::StatusCenter),
        c("Open terminal here", "F4", MenuAction::OpenTerminal),
        c("Zoom in", "Ctrl++", MenuAction::ZoomIn),
        c("Zoom out", "Ctrl+-", MenuAction::ZoomOut),
        c("Reset zoom", "Ctrl+0", MenuAction::ZoomReset),
        c("Open settings", "Ctrl+,", MenuAction::Settings),
    ];
    cmds.retain(|cmd| match &cmd.action {
        MenuAction::DeletePermanent => cfg.menu_delete,
        MenuAction::CompressAs(_) | MenuAction::Extract | MenuAction::SmartExtract => cfg.menu_compress,
        MenuAction::RotateLeft | MenuAction::RotateRight | MenuAction::SetWallpaper => cfg.menu_image,
        MenuAction::OpenTerminal => cfg.menu_terminal,
        _ => true,
    });
    cmds
}

#[derive(Clone, Copy)]
pub enum MenuKey {
    Up,
    Down,
    Left,
    Right,
    Enter,
}

impl FilesApp {
    // ----- thumbnails --------------------------------------------------------------------------

    pub fn request_thumbs(&mut self, cx: &mut Context<Self>) {
        if !self.cfg.thumbnails || self.thumb_running {
            return;
        }
        let mut jobs: Vec<PathBuf> = Vec::new();
        'outer: for pane in &self.tab().panes {
            for e in &pane.entries {
                if e.is_dir && !self.cfg.folder_previews {
                    continue;
                }
                let video_needs_strip = e.thumb_kind == Some(fsops::ThumbKind::Video)
                    && !fsops::video_large_thumb_ready(&e.path, e.modified);
                if (e.thumb.is_none() || video_needs_strip) && e.thumb_kind.is_some() && !self.thumb_seen.contains(&e.path) {
                    let waiting = self.thumb_retry.get(&e.path).is_some_and(|(fails, at, modified, size)| {
                        *modified == e.modified && *size == e.size && (*fails >= 6 || Instant::now() < *at)
                    });
                    if waiting {
                        continue;
                    }
                    jobs.push(e.path.clone());
                    if jobs.len() >= 400 {
                        break 'outer;
                    }
                }
            }
        }
        if jobs.is_empty() {
            return;
        }
        for j in &jobs {
            self.thumb_seen.insert(j.clone());
        }
        dbg_log!("generating {} thumbnails", jobs.len());
        self.thumb_running = true;
        cx.spawn(async move |this, cx| {
            for chunk in jobs.chunks(4) {
                let chunk = chunk.to_vec();
                let res = cx.background_executor().spawn(async move { fsops::thumbnail_batch(chunk) }).await;
                let alive = this.update(cx, |this, cx| {
                    this.apply_thumbs(res, cx);
                    cx.notify();
                });
                if alive.is_err() {
                    return;
                }
            }
            this.update(cx, |this, cx| {
                this.thumb_running = false;
                this.request_thumbs(cx);
            })
            .ok();
        })
        .detach();
    }

    fn apply_thumbs(&mut self, res: Vec<(PathBuf, Option<PathBuf>)>, cx: &mut Context<Self>) {
        let now = Instant::now();
        let mut map: std::collections::HashMap<PathBuf, Arc<std::path::Path>> = std::collections::HashMap::new();
        for (path, thumb) in res {
            self.thumb_seen.remove(&path);
            match thumb {
                Some(t) => {
                    self.thumb_retry.remove(&path);
                    gpui::ImageSource::from(t.as_path()).remove_asset(cx);
                    map.insert(path, Arc::from(t.as_path()));
                }
                None => {
                    let (modified, size) = self
                        .tabs
                        .iter()
                        .flat_map(|tab| tab.panes.iter())
                        .flat_map(|pane| pane.entries.iter())
                        .find(|e| e.path == path)
                        .map(|e| (e.modified, e.size))
                        .unwrap_or((None, 0));
                    let fails = self.thumb_retry.get(&path).map(|r| r.0).unwrap_or(0).saturating_add(1);
                    let delay = match fails {
                        1 => 700,
                        2 => 1800,
                        3 => 4000,
                        _ => 10000,
                    };
                    self.thumb_retry.insert(path, (fails, now + Duration::from_millis(delay), modified, size));
                }
            }
        }
        if map.is_empty() {
            return;
        }
        for tab in &mut self.tabs {
            for pane in &mut tab.panes {
                for e in pane.all.iter_mut().chain(pane.entries.iter_mut()) {
                    if e.is_dir && self.cfg.folder_previews {
                        if e.thumb.is_none() {
                            let previews = fsops::cached_folder_previews(&e.path, e.modified);
                            if !previews.is_empty() {
                                e.thumb = previews.first().cloned();
                                e.folder_previews = previews;
                            }
                        }
                    } else if let Some(t) = map.get(&e.path) {
                        e.thumb = Some(t.clone());
                    }
                }
            }
        }
        self.update_preview();
    }

    // ----- menus: keyboard navigation ----------------------------------------------------------

    pub fn menu_nav(&mut self, key: MenuKey, cx: &mut Context<Self>) {
        let Some(menu) = self.menu.as_mut() else { return };
        let in_sub = menu.sub_focus.is_some();
        let list: Vec<MenuItem> = match (in_sub, menu.open_sub) {
            (true, Some(i)) => menu.items[i].sub.clone(),
            _ => menu.items.clone(),
        };
        let cur = if in_sub { menu.sub_focus } else { menu.focus };
        let usable = |i: usize| !list[i].is_sep() && list[i].enabled;
        let step = |from: Option<usize>, dir: isize| -> Option<usize> {
            let n = list.len() as isize;
            if n == 0 {
                return None;
            }
            let mut i = from.map(|x| x as isize).unwrap_or(if dir > 0 { -1 } else { n });
            for _ in 0..n {
                i = (i + dir).rem_euclid(n);
                if usable(i as usize) {
                    return Some(i as usize);
                }
            }
            None
        };
        let mut run: Option<MenuAction> = None;
        match key {
            MenuKey::Down | MenuKey::Up => {
                let next = step(cur, if matches!(key, MenuKey::Down) { 1 } else { -1 });
                if in_sub {
                    menu.sub_focus = next;
                } else {
                    menu.focus = next;
                    menu.open_sub = None;
                }
            }
            MenuKey::Right | MenuKey::Enter => {
                if let (false, Some(f)) = (in_sub, menu.focus) {
                    if menu.items[f].has_sub() {
                        menu.open_sub = Some(f);
                        menu.sub_focus = menu.items[f].sub.iter().position(|i| !i.is_sep() && i.enabled);
                    } else if matches!(key, MenuKey::Enter) {
                        run = menu.items[f].action.clone().filter(|_| menu.items[f].enabled);
                    }
                } else if let (true, Some(f)) = (in_sub, cur) {
                    if matches!(key, MenuKey::Enter) {
                        run = list[f].action.clone();
                    }
                } else if cur.is_none() && !in_sub {
                    menu.focus = step(None, 1);
                }
            }
            MenuKey::Left => {
                if in_sub {
                    menu.sub_focus = None;
                    menu.open_sub = None;
                } else {
                    self.menu = None;
                }
            }
        }
        match run {
            Some(a) => self.run_menu_action(a, cx),
            None => cx.notify(),
        }
    }

    // ----- command palette ---------------------------------------------------------------------

    pub fn open_palette(&mut self, cx: &mut Context<Self>) {
        self.palette_cmds = palette_commands(&self.cfg);
        self.palette_sel = 0;
        self.start_edit(Edit::Palette, String::new(), cx);
    }

    /// Indices into `palette_cmds`, best match first.
    pub fn palette_matches(&self) -> Vec<usize> {
        let q = self.edit_buf.text.trim();
        let q = q.strip_prefix('>').unwrap_or(q).trim();
        let mut scored: Vec<(i32, usize)> = self
            .palette_cmds
            .iter()
            .enumerate()
            .filter_map(|(i, c)| fuzzy_score(q, &c.label).map(|s| (s, i)))
            .collect();
        scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        scored.into_iter().map(|(_, i)| i).take(12).collect()
    }

    pub fn run_palette_selected(&mut self, cx: &mut Context<Self>) {
        let matches = self.palette_matches();
        let action = matches.get(self.palette_sel).map(|&i| self.palette_cmds[i].action.clone());
        self.palette_cmds.clear();
        match action {
            Some(a) => self.run_menu_action(a, cx),
            None => cx.notify(),
        }
    }

    // ----- drag and drop -----------------------------------------------------------------------

    /// Dolphin behaviour: Ctrl = copy, Shift = move, otherwise ask with a small menu.
    pub fn drop_files(&mut self, mut paths: Vec<PathBuf>, dest: PathBuf, mods: Modifiers, pos: Point<Pixels>, cx: &mut Context<Self>) {
        dbg_log!("drop {} item(s) onto {}", paths.len(), dest.display());
        paths.retain(|p| *p != dest);
        if paths.is_empty() {
            return;
        }
        if mods.control {
            self.transfer_to(paths, dest, false, cx);
        } else if mods.shift {
            self.transfer_to(paths, dest, true, cx);
        } else {
            self.pending_drop = Some(PendingDrop { paths, dest });
            let items = vec![
                MenuItem::new("Move Here", MenuAction::DropMove).icon("go-jump"),
                MenuItem::new("Copy Here", MenuAction::DropCopy).icon("edit-copy"),
                MenuItem::new("Link Here", MenuAction::DropLink).icon("edit-link"),
                MenuItem::sep(),
                MenuItem::new("Cancel", MenuAction::Noop).icon("dialog-cancel"),
            ];
            self.open_menu(items, pos, cx);
        }
    }

    pub fn finish_drop(&mut self, action: &MenuAction, cx: &mut Context<Self>) {
        let Some(d) = self.pending_drop.take() else { return };
        match action {
            MenuAction::DropMove => self.transfer_to(d.paths, d.dest, true, cx),
            MenuAction::DropCopy => self.transfer_to(d.paths, d.dest, false, cx),
            MenuAction::DropLink => {
                let (paths, dest) = (d.paths, d.dest);
                self.run_task(
                    "Linking…",
                    move || {
                        let mut out = Vec::new();
                        for p in &paths {
                            match fsops::link_here(p, &dest) {
                                Ok(l) => out.push(l),
                                Err(e) => return (out, Some(e.to_string())),
                            }
                        }
                        (out, None)
                    },
                    |this, (out, err), cx| {
                        if !out.is_empty() {
                            this.undo.push(Undo::Copied(out.clone()));
                        }
                        this.say(match err {
                            Some(e) => format!("Couldn't create link: {e}"),
                            None => format!("Created {} link{}", out.len(), plural(out.len())),
                        });
                        this.reload_all();
                        this.changed(cx);
                    },
                    cx,
                );
            }
            _ => {}
        }
    }

    // ----- open with / split -------------------------------------------------------------------

    pub fn open_with(&mut self, app: Arc<fsops::AppInfo>, cx: &mut Context<Self>) {
        let mut paths = self.pane().selected_paths();
        if paths.is_empty() {
            paths = vec![self.pane().path.clone()];
        }
        if !fsops::launch_app(&app, &paths) {
            self.say(format!("Couldn't start {}", app.name));
        }
        cx.notify();
    }

    pub fn open_in_split(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let o = self.opts();
        let tab = self.tab_mut();
        if tab.panes.len() == 1 {
            tab.panes.push(Pane::new(path));
        } else {
            let other = 1 - tab.active_pane;
            tab.panes[other].path = path;
            tab.panes[other].search = None;
        }
        let other = if tab.panes.len() == 2 { 1 - tab.active_pane } else { 0 };
        tab.panes[other].reload(&o);
        tab.active_pane = other;
        self.changed(cx);
    }

    // ----- settings, zoom, type-ahead ----------------------------------------------------------

    pub fn after_cfg_change(&mut self, cx: &mut Context<Self>) {
        self.cfg.save();
        crate::desktop::sync_default_file_manager(self.cfg.default_file_manager);
        let (theme, font) = Theme::load(self.cfg.theme);
        self.theme = theme;
        self.font = font;
        cx.set_reduce_motion(!self.cfg.animations);
        self.reset_thumb_jobs();
        self.git_for = None;
        self.reload_all();
        self.refresh_folder_counts(cx);
        self.changed(cx);
    }

    /// Duration for a one-shot UI animation, or `None` when animations are turned off.
    pub fn motion(&self, ms: u64) -> Option<std::time::Duration> {
        self.cfg.animations.then(|| std::time::Duration::from_millis(self.cfg.anim_speed.scale(ms)))
    }

    pub fn zoom(&mut self, dir: i32, cx: &mut Context<Self>) {
        let grid = matches!(self.layout(), ViewMode::Grid | ViewMode::Cards);
        let (sizes, cur): (&[u32], u32) =
            if grid { (&GRID_SIZES, self.cfg.grid_icon) } else { (&LIST_SIZES, self.cfg.list_icon) };
        let ix = sizes.iter().position(|s| *s >= cur).unwrap_or(0) as i32;
        let next = sizes[(ix + dir).clamp(0, sizes.len() as i32 - 1) as usize];
        if grid {
            self.cfg.grid_icon = next;
        } else {
            self.cfg.list_icon = next;
        }
        self.cfg.save();
        cx.notify();
    }

    pub fn zoom_reset(&mut self, cx: &mut Context<Self>) {
        if matches!(self.layout(), ViewMode::Grid | ViewMode::Cards) {
            self.cfg.grid_icon = 64;
        } else {
            self.cfg.list_icon = 22;
        }
        self.cfg.save();
        cx.notify();
    }

    pub fn type_ahead(&mut self, ch: &str, cx: &mut Context<Self>) {
        let now = Instant::now();
        if self.ta_time.is_none_or(|t| now.duration_since(t) > Duration::from_millis(1000)) {
            self.ta_buf.clear();
        }
        self.ta_time = Some(now);
        let typed = ch.to_lowercase();
        // Files/Explorer: pressing the same letter again walks to the next match.
        let cycle = typed.chars().count() == 1
            && !self.ta_buf.is_empty()
            && self.ta_buf.chars().all(|c| typed.contains(c));
        if cycle {
            self.ta_buf = typed;
        } else {
            self.ta_buf.push_str(&typed);
        }
        let q = self.ta_buf.clone();
        let from_next = cycle || q.chars().count() == 1;
        let show_ext = self.cfg.show_extensions;
        let cols = match self.layout() {
            ViewMode::Grid | ViewMode::List | ViewMode::Cards => self.grid_cols.max(1),
            _ => 1,
        };
        let group = self.cfg.group_by;
        let names: Vec<String> = self
            .pane()
            .entries
            .iter()
            .map(|e| fsops::display_name(&e.name, e.is_dir, show_ext).to_lowercase())
            .collect();
        let found = type_ahead_find(&names, self.pane().cursor, &q, from_next);
        let Some(ix) = found else { return };
        let p = self.pane_mut();
        p.rebuild_visual(group, cols);
        p.select_only(ix);
        let row = p.visual_row_of(ix);
        p.scroll.scroll_to_item(row, ScrollStrategy::Nearest);
        self.changed(cx);
    }

    // ----- scrollbar dragging ------------------------------------------------------------------

    pub fn sb_move(&mut self, mouse_y: f32, cx: &mut Context<Self>) {
        let Some((pane_ix, start_y, start_off)) = self.sb_drag else { return };
        let Some(pane) = self.tab().panes.get(pane_ix) else { return };
        let base = pane.scroll.0.borrow().base_handle.clone();
        let view_h = f32::from(base.bounds().size.height);
        let max = f32::from(base.max_offset().y);
        if max <= 0.0 || view_h <= 0.0 {
            return;
        }
        let thumb_h = (view_h * view_h / (view_h + max)).max(28.0);
        let track = (view_h - thumb_h).max(1.0);
        let off = (start_off + (mouse_y - start_y) * max / track).clamp(0.0, max);
        base.set_offset(point(base.offset().x, px(-off)));
        cx.notify();
    }

    // ----- folders tree panel ------------------------------------------------------------------

    pub fn tree_children(&mut self, path: &PathBuf) -> Vec<(SharedString, PathBuf)> {
        if let Some(c) = self.folder_children.get(path) {
            return c.clone();
        }
        let show_hidden = self.cfg.show_hidden;
        let mut kids: Vec<(SharedString, PathBuf)> = std::fs::read_dir(path)
            .map(|rd| {
                rd.flatten()
                    .filter(|e| e.path().is_dir())
                    .filter(|e| show_hidden || !e.file_name().to_string_lossy().starts_with('.'))
                    .map(|e| (SharedString::from(e.file_name().to_string_lossy().into_owned()), e.path()))
                    .collect()
            })
            .unwrap_or_default();
        kids.sort_by_key(|(n, _)| n.to_lowercase());
        self.folder_children.insert(path.clone(), kids.clone());
        kids
    }

    pub fn reveal(&mut self, path: &PathBuf) {
        let home = fsops::home_dir();
        let under_home = path.starts_with(&home);
        for a in path.ancestors() {
            // Inside Home we keep "/" collapsed so the tree stays short.
            if a.as_os_str().is_empty() || (under_home && !a.starts_with(&home)) {
                continue;
            }
            self.expanded.insert(a.to_path_buf());
        }
    }

    pub fn toggle_expand(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if !self.expanded.remove(&path) {
            self.expanded.insert(path);
        }
        cx.notify();
    }

    /// Flattened visible tree: (depth, name, path, expanded).
    pub fn tree_rows(&mut self) -> Vec<(usize, SharedString, PathBuf, bool)> {
        let mut out = Vec::new();
        let roots: [(SharedString, PathBuf); 2] =
            [(fsops::personal_folder_label().into(), fsops::home_dir()), ("Root".into(), PathBuf::from("/"))];
        for (rname, rpath) in roots {
            let mut stack: Vec<(usize, SharedString, PathBuf)> = vec![(0, rname, rpath)];
            while let Some((depth, name, path)) = stack.pop() {
                let open = self.expanded.contains(&path);
                out.push((depth, name, path.clone(), open));
                if open && out.len() < 3000 {
                    let kids = self.tree_children(&path);
                    for (n, p) in kids.into_iter().rev() {
                        stack.push((depth + 1, n, p));
                    }
                }
            }
        }
        out
    }

    pub fn open_subfolder_menu(&mut self, path: PathBuf, pos: Point<Pixels>, cx: &mut Context<Self>) {
        let cur = self.pane().path.clone();
        let kids = self.tree_children(&path);
        let mut items: Vec<MenuItem> = kids
            .into_iter()
            .take(80)
            .map(|(name, p)| MenuItem::new(name, MenuAction::OpenPath(p.clone())).checked(cur.starts_with(&p)).icon("folder"))
            .collect();
        if items.is_empty() {
            items.push(MenuItem::new("No subfolders", MenuAction::Noop).enabled(false));
        }
        self.open_menu(items, pos, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn type_ahead_jumps_to_first_matching_name() {
        let n = names(&["alpha", "guest-icons", "notes", "games"]);
        assert_eq!(type_ahead_find(&n, None, "g", true), Some(1));
    }

    #[test]
    fn type_ahead_cycles_when_the_same_letter_is_repeated() {
        let n = names(&["alpha", "guest-icons", "notes", "games"]);
        assert_eq!(type_ahead_find(&n, Some(1), "g", true), Some(3));
        assert_eq!(type_ahead_find(&n, Some(3), "g", true), Some(1));
    }

    #[test]
    fn type_ahead_keeps_a_multi_letter_prefix_on_the_current_item() {
        let n = names(&["gate", "guest-icons", "games"]);
        assert_eq!(type_ahead_find(&n, Some(1), "gu", false), Some(1));
        assert_eq!(type_ahead_find(&n, Some(1), "ga", false), Some(2));
    }

    #[test]
    fn typed_printable_falls_back_to_the_key_name() {
        assert_eq!(typed_printable("g", Some("g"), false).as_deref(), Some("g"));
        assert_eq!(typed_printable("g", None, false).as_deref(), Some("g"));
        assert_eq!(typed_printable("g", None, true).as_deref(), Some("G"));
        assert_eq!(typed_printable("space", Some(" "), false), None);
        assert_eq!(typed_printable("enter", None, false), None);
    }
}
