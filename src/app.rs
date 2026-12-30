//! Application state and behaviour. Rendering lives in ui.rs, menus/dialogs in menu.rs.

use std::{
    cell::Cell,
    collections::{HashMap, HashSet},
    fs,
    io::Read,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use gpui::{
    ClipboardItem, Context, FocusHandle, Focusable, KeyDownEvent, Modifiers, ScrollStrategy,
    SharedString,
};

use crate::desktop::{self, DesktopRequest};
use crate::fsops::{self, Conflict, Drive, OpProgress, SearchKind, SortKey, Undo};
use crate::model::*;
use crate::textedit::TextBuf;
use crate::theme::Theme;

pub struct FilesApp {
    pub tabs: Vec<Tab>,
    pub active: usize,
    pub cfg: Config,
    pub theme: Theme,
    pub font: Option<String>,
    pub drives: Vec<Drive>,
    pub clipboard: Option<(Vec<PathBuf>, bool)>,
    pub undo: Vec<Undo>,
    pub redo: Vec<Undo>,
    pub edit: Option<Edit>,
    pub edit_buf: TextBuf,
    pub menu: Option<Menu>,
    /// Scroll position of the open menu. Reset whenever a menu opens.
    pub menu_scroll: gpui::ScrollHandle,
    /// Listing clicks are ignored until this instant, so the click that closed a menu
    /// cannot also select or open the file that was under the pointer.
    pub menu_closed_at: Option<Instant>,
    pub dialog: Option<Dialog>,
    pub status: Option<SharedString>,
    pub busy: Option<SharedString>,
    pub preview: Option<PreviewData>,
    pub grid_cols: usize,
    pub pane_w: f32,
    /// Set by a row's click/right-click so the pane behind it knows the event was handled.
    pub row_consumed: bool,
    pub last_title: String,
    pub thumb_seen: HashSet<PathBuf>,
    /// Failed thumbnail attempts: path -> (fail count, next retry, mtime, size).
    pub thumb_retry: HashMap<PathBuf, (u8, Instant, Option<std::time::SystemTime>, u64)>,
    pub thumb_running: bool,
    pub sb_drag: Option<(usize, f32, f32)>,
    pub ta_buf: String,
    pub ta_time: Option<Instant>,
    /// Horizontal scroll of the active text field, in pixels.
    pub edit_scroll: f32,
    pub edit_drag: bool,
    pub expanded: HashSet<PathBuf>,
    pub folder_children: HashMap<PathBuf, Vec<(SharedString, PathBuf)>>,
    pub last_revealed: Option<PathBuf>,
    pub last_open: Option<Instant>,
    pub ops: Vec<Operation>,
    pub next_op: u64,
    pub status_center: bool,
    pub ticker_running: bool,
    pub palette_cmds: Vec<PaletteCommand>,
    pub palette_sel: usize,
    pub col_cache: HashMap<PathBuf, Vec<fsops::Entry>>,
    pub recent: Vec<fsops::Entry>,
    pub folder_sizes: HashMap<PathBuf, u64>,
    pub closed_tabs: Vec<Tab>,
    folder_size_running: bool,
    pub band: Option<RubberBand>,
    pub band_consumed: bool,
    pub listing_bounds: Vec<(f32, f32, f32, f32)>,
    pub watch: Option<crate::watch::FsWatch>,
    pub poll_tick: u32,
    pub dev_sig: String,
    pub vw: f32,
    pub vh: f32,
    pub props_w: f32,
    pub props_h: f32,
    pub props_resize: Option<(f32, f32, f32, f32)>,
    /// Details column being resized: 0 size, 1 date, 2 type, plus the pointer x and width at drag start.
    pub col_drag: Option<(u8, f32, u32)>,
    pub focus: FocusHandle,
    pub preview_seq: u64,
    pub settings_page: u8,
    pub settings_query: String,
    pub settings_scroll: gpui::ScrollHandle,
    pub git: Option<fsops::GitInfo>,
    pub git_for: Option<PathBuf>,
    git_running: bool,
    pub check_consumed: bool,
    pub search_everywhere: bool,
    pub search_gen: u64,
    pub folder_counts: HashMap<PathBuf, u64>,
    folder_count_running: bool,
    pub allow_close: bool,
    cfg_save_pending: bool,
    /// Tab index being dragged, and whether the pointer has left this window.
    pub tab_tear: Option<(usize, bool)>,
    /// A listing reload happened while a pane was showing search results.
    search_reload: bool,
    pub shortcut_edit: Option<String>,
    pub settings_status_open: bool,
    pub settings_transparency_open: bool,
    /// Settings stay open while this asks before a full reset.
    pub confirm_reset: Option<ResetAsk>,
    pub archive_opens: Vec<(PathBuf, PathBuf, PathBuf, std::time::SystemTime)>,
    /// Folder created by "New folder with selection", undone together with the move.
    pending_new_folder: Option<PathBuf>,
    /// Focused dialog button. `usize::MAX` means the default (usually the last) button.
    pub dialog_btn: usize,
    pub dialog_btn_count: Cell<usize>,
    pub dialog_btn_draw: Cell<usize>,
}

impl Focusable for FilesApp {
    fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
        self.focus.clone()
    }
}

impl FilesApp {
    pub fn open(paths: Vec<PathBuf>, cx: &mut Context<Self>) -> Self {
        let mut cfg = Config::load();
        let animations = cfg.animations;
        let search_everywhere = cfg.search_everywhere_default;
        let props_w = cfg.props_w as f32;
        let props_h = cfg.props_h as f32;
        let (theme, font) = Theme::load(cfg.theme);
        let mut select_after: Option<PathBuf> = None;
        let mut start = match cfg.startup {
            Startup::Last => match &cfg.last_path {
                Some(p) if p.is_dir() || fsops::is_home_page(p) => p.clone(),
                _ => fsops::home_page(),
            },
            Startup::Personal => fsops::home_dir(),
            Startup::Home => fsops::home_page(),
        };
        let mut extra_tabs = Vec::new();
        let mut restored: Option<(Vec<Tab>, usize)> = None;
        if paths.is_empty() && cfg.restore_session && !cfg.session.is_empty() {
            let mut tabs = Vec::new();
            for saved in &cfg.session {
                let mut panes = Vec::new();
                for path in &saved.panes {
                    let path = if path.is_dir() || fsops::is_home_page(path) {
                        path.clone()
                    } else {
                        fsops::home_page()
                    };
                    panes.push(Pane::new(path));
                }
                if panes.is_empty() {
                    panes.push(Pane::new(fsops::home_page()));
                }
                let active_pane = saved.active_pane.min(panes.len() - 1);
                tabs.push(Tab { panes, active_pane });
            }
            if !tabs.is_empty() {
                let active = cfg.session_active.min(tabs.len() - 1);
                start = tabs[active].panes[tabs[active].active_pane].path.clone();
                restored = Some((tabs, active));
            }
        }
        if let Some(first) = paths.first() {
            if first.is_dir() {
                start = first.clone();
            } else if let Some(parent) = first.parent() {
                start = parent.to_path_buf();
                select_after = Some(first.clone());
            }
            for p in paths.iter().skip(1) {
                if p.is_dir() {
                    extra_tabs.push(p.clone());
                } else if let Some(parent) = p.parent() {
                    extra_tabs.push(parent.to_path_buf());
                }
            }
        }
        cfg.apply_folder_view(&start);
        cfg.apply_folder_view(&start);
        let (tabs, active) = if let Some((tabs, active)) = restored {
            (tabs, active)
        } else {
            let mut tabs = vec![Tab::new(start)];
            tabs.extend(extra_tabs.into_iter().map(Tab::new));
            (tabs, 0)
        };
        let mut app = Self {
            tabs,
            active,
            cfg,
            theme,
            font,
            drives: fsops::drives(),
            clipboard: None,
            undo: Vec::new(),
            redo: Vec::new(),
            edit: None,
            edit_buf: TextBuf::default(),
            menu: None,
            menu_scroll: gpui::ScrollHandle::new(),
            settings_scroll: gpui::ScrollHandle::new(),
            menu_closed_at: None,
            dialog: None,
            status: None,
            busy: None,
            preview: None,
            grid_cols: 6,
            pane_w: 900.0,
            row_consumed: false,
            last_title: String::new(),
            thumb_seen: HashSet::new(),
            thumb_retry: HashMap::new(),
            thumb_running: false,
            sb_drag: None,
            ta_buf: String::new(),
            ta_time: None,
            edit_scroll: 0.0,
            edit_drag: false,
            expanded: HashSet::new(),
            folder_children: HashMap::new(),
            last_revealed: None,
            last_open: None,
            ops: Vec::new(),
            next_op: 1,
            status_center: false,
            ticker_running: false,
            palette_cmds: Vec::new(),
            palette_sel: 0,
            col_cache: HashMap::new(),
            recent: Vec::new(),
            folder_sizes: HashMap::new(),
            closed_tabs: Vec::new(),
            folder_size_running: false,
            band: None,
            band_consumed: false,
            listing_bounds: vec![(0.0, 0.0, 0.0, 0.0), (0.0, 0.0, 0.0, 0.0)],
            watch: crate::watch::FsWatch::new(),
            poll_tick: 0,
            dev_sig: fsops::device_signature(),
            vw: 1280.0,
            vh: 800.0,
            props_w,
            props_h,
            props_resize: None,
            col_drag: None,
            focus: cx.focus_handle(),
            preview_seq: 0,
            settings_page: 0,
            settings_query: String::new(),
            git: None,
            git_for: None,
            git_running: false,
            check_consumed: false,
            search_everywhere,
            search_gen: 0,
            folder_counts: HashMap::new(),
            folder_count_running: false,
            allow_close: false,
            cfg_save_pending: false,
            tab_tear: None,
            search_reload: false,
            shortcut_edit: None,
            settings_status_open: true,
            settings_transparency_open: true,
            confirm_reset: None,
            archive_opens: Vec::new(),
            pending_new_folder: None,
            dialog_btn: usize::MAX,
            dialog_btn_count: Cell::new(0),
            dialog_btn_draw: Cell::new(0),
        };
        cx.set_reduce_motion(!animations);
        app.reload_all();
        if let Some(path) = select_after {
            app.pane_mut().select_paths(&[path]);
        }
        let here = app.pane().path.clone();
        app.remember_dir(&here);
        app.recent = fsops::recent_files(12);
        if let Some(journal) = crate::journal::unfinished().into_iter().next() {
            let n = journal.done.len();
            let left = journal.remaining().len();
            app.set_dialog(Dialog::JournalRecover {
                path: journal.path.clone(),
                summary: format!("{n} file{} finished, {left} left", plural(n)),
            });
        }
        app.sync_watch();
        app.refresh_folder_sizes(cx);
        app.refresh_folder_counts(cx);
        app.request_thumbs(cx);
        app.apply_shot_hook(cx);
        cx.on_app_quit(|this, _| {
            this.flush_save();
            async {}
        })
        .detach();
        // Background housekeeping: live folder refresh and USB/mount hot-plug detection.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(400)).await;
                if this.update(cx, |this, cx| this.poll_background(cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
        app
    }

    /// Screenshot helper. `KFILES_SHOT` opens a settings page or a menu on launch.
    fn apply_shot_hook(&mut self, cx: &mut Context<Self>) {
        let Ok(shot) = std::env::var("KFILES_SHOT") else { return };
        match shot.as_str() {
            "settings" | "settings-layout" | "settings-behaviour" | "settings-appearance" | "settings-appearance-off" | "settings-shortcuts" | "settings-search" | "settings-context" | "settings-reset" => {
                self.set_dialog(Dialog::Settings);
                self.settings_page = match shot.as_str() {
                    "settings-layout" => 1,
                    "settings-behaviour" => 2,
                    "settings-appearance" | "settings-appearance-off" => 3,
                    "settings-context" => 4,
                    "settings-shortcuts" => 6,
                    _ => 0,
                };
                if shot == "settings-reset" {
                    self.confirm_reset = Some(ResetAsk::Settings);
                }
                if shot == "settings-appearance" {
                    self.cfg.transparency = true;
                    self.settings_transparency_open = true;
                }
                if let Ok(off) = std::env::var("KFILES_SETTINGS_SCROLL") {
                    if let Ok(y) = off.parse::<f32>() {
                        self.settings_scroll.set_offset(gpui::Point::new(gpui::px(0.), gpui::px(-y)));
                    }
                }
                if shot == "settings-search" {
                    self.settings_query = std::env::var("KFILES_SETTINGS_QUERY").unwrap_or_else(|_| "session".into());
                }
            }
            "menu-folder" | "menu-file" | "menu-bg" | "menu-actions" | "menu-advanced" | "menu-copyto" => {
                if shot == "menu-advanced" {
                    self.cfg.apply_power_menu();
                }
                if shot != "menu-bg" {
                    let want_dir = shot == "menu-folder" || shot == "menu-actions";
                    if let Some(entry) = self.pane().entries.iter().find(|e| e.is_dir == want_dir).cloned() {
                        self.pane_mut().select_paths(&[entry.path]);
                    }
                }
                let items = if shot == "menu-bg" { self.background_menu_items() } else { self.item_menu_items() };
                let (x, y) = if std::env::var("KFILES_SHOT_CORNER").is_ok() { (640., 420.) } else { (420., 180.) };
                self.open_menu(items, gpui::Point::new(gpui::px(x), gpui::px(y)), cx);
                if std::env::var_os("KFILES_SHOT_SCROLL").is_some() {
                    self.menu_scroll.set_offset(gpui::Point::new(gpui::px(0.), gpui::px(-400.)));
                }
                if shot == "menu-folder" || shot == "menu-actions" || shot == "menu-advanced" || shot == "menu-copyto" {
                    let want = if shot == "menu-actions" {
                        "Actions"
                    } else if shot == "menu-advanced" {
                        "Advanced"
                    } else if shot == "menu-copyto" {
                        "Copy to…"
                    } else {
                        "Open in…"
                    };
                    if let Some(menu) = self.menu.as_mut() {
                        if let Some(ix) = menu.items.iter().position(|item| item.label.as_ref() == want) {
                            menu.open_sub = Some(ix);
                            menu.focus = Some(ix);
                        }
                    }
                }
            }
            _ => {}
        }
        cx.notify();
    }

    /// Opens a window that keeps an existing tab, including its history and split.
    pub fn open_detached(tab: Tab, cx: &mut Context<Self>) -> Self {
        let path = tab
            .panes
            .get(tab.active_pane)
            .map(|p| p.path.clone())
            .unwrap_or_else(fsops::home_page);
        let mut app = Self::open(vec![path], cx);
        app.tabs = vec![tab];
        app.active = 0;
        app.sync_watch();
        app
    }

    /// Watches the folders currently shown. When folder sizes are on, also watches
    /// the visible subfolders so a nested change can refresh those sizes.
    pub fn sync_watch(&mut self) {
        let mut want: HashMap<PathBuf, bool> = HashMap::new();
        let columns = matches!(self.layout(), ViewMode::Columns);
        for tab in &self.tabs {
            for pane in &tab.panes {
                if fsops::is_home_page(&pane.path) || pane.in_archive() || !pane.path.is_dir() {
                    continue;
                }
                if pane.search.is_some() {
                    want.insert(pane.path.clone(), true);
                    continue;
                }
                want.entry(pane.path.clone()).or_insert(false);
                if columns {
                    for ancestor in pane.path.ancestors().skip(1) {
                        if ancestor.as_os_str().is_empty() {
                            break;
                        }
                        want.entry(ancestor.to_path_buf()).or_insert(false);
                    }
                }
                if self.cfg.folder_sizes {
                    for e in &pane.entries {
                        if e.is_dir {
                            want.entry(e.path.clone()).or_insert(false);
                        }
                    }
                }
            }
        }
        if let Some(w) = self.watch.as_mut() {
            w.set_watches(want);
        }
    }

    fn poll_background(&mut self, cx: &mut Context<Self>) {
        self.poll_tick = self.poll_tick.wrapping_add(1);
        let dirty = self.watch.as_ref().map(|w| w.take_dirty()).unwrap_or_default();
        if !dirty.is_empty() {
            let o = self.opts();
            let mut any = false;
            for tab in &mut self.tabs {
                for pane in &mut tab.panes {
                    if pane.search.is_none() && !pane.in_archive() && !fsops::is_home_page(&pane.path) && dirty.contains(&pane.path) {
                        pane.reload(&o);
                        any = true;
                    }
                }
            }
            let mut cols_dirty = false;
            for path in &dirty {
                cols_dirty |= self.col_cache.remove(path).is_some();
                if let Some(parent) = path.parent() {
                    cols_dirty |= self.col_cache.remove(parent).is_some();
                }
                if path.is_dir() {
                    fsops::invalidate_folder_previews(path);
                }
                if let Some(parent) = path.parent() {
                    fsops::invalidate_folder_previews(parent);
                }
            }
            self.invalidate_size_caches(&dirty);
            if any || cols_dirty {
                self.col_cache.clear();
                self.folder_children.clear();
                self.git_for = None;
                // A rewritten clip keeps the same path, so drop old thumbnail jobs and try again.
                self.forget_missing_thumbs();
                self.bust_preview_images(&dirty, cx);
                self.changed(cx);
            } else if self.cfg.folder_sizes || self.cfg.folder_counts {
                self.bust_preview_images(&dirty, cx);
                self.refresh_folder_sizes(cx);
                self.refresh_folder_counts(cx);
                cx.notify();
            } else {
                self.bust_preview_images(&dirty, cx);
            }
            self.refresh_dirty_searches(&dirty, cx);
        }
        if self.poll_tick % 4 == 0 {
            let sig = fsops::device_signature();
            if sig != self.dev_sig {
                self.dev_sig = sig;
                self.spawn_bg(fsops::drives, |this, d, cx| {
                    this.drives = d;
                    cx.notify();
                }, cx);
            }
        }
        // Git is refreshed when the open folder changes. A slow check still catches
        // edits in subfolders, which the non-recursive folder watcher does not see.
        if self.cfg.git_status && self.poll_tick % 20 == 0 {
            self.git_for = None;
            self.refresh_git(cx);
        }
        self.sync_watch();
        self.check_archive_edits(cx);
        self.drain_desktop_requests(cx);
        self.request_thumbs(cx);
    }

    fn drain_desktop_requests(&mut self, cx: &mut Context<Self>) {
        let reqs = desktop::take_requests();
        if reqs.is_empty() {
            return;
        }
        cx.activate(true);
        for req in reqs {
            self.apply_desktop_request(req, cx);
        }
    }

    fn apply_desktop_request(&mut self, req: DesktopRequest, cx: &mut Context<Self>) {
        match req {
            DesktopRequest::OpenPaths(paths) if paths.is_empty() => {
                cx.notify();
            }
            DesktopRequest::OpenPaths(paths) | DesktopRequest::ShowFolders(paths) => {
                self.open_desktop_paths(paths, false, cx);
            }
            DesktopRequest::ShowItems(paths) => self.reveal_desktop_items(paths, false, cx),
            DesktopRequest::ShowProperties(paths) => self.reveal_desktop_items(paths, true, cx),
        }
    }

    fn open_desktop_paths(&mut self, paths: Vec<PathBuf>, properties: bool, cx: &mut Context<Self>) {
        let existing: Vec<PathBuf> = paths.into_iter().filter(|p| fsops::path_present(p)).collect();
        if existing.is_empty() {
            return;
        }
        let mut first = true;
        for path in existing {
            if path.is_dir() {
                if first {
                    self.navigate(path, cx);
                    first = false;
                } else {
                    self.new_tab_at(path, cx);
                }
            } else if let Some(parent) = path.parent().map(Path::to_path_buf) {
                if first {
                    self.navigate(parent, cx);
                    first = false;
                } else {
                    self.new_tab_at(parent, cx);
                }
                self.pane_mut().select_paths(&[path]);
            }
        }
        if properties {
            self.open_properties(cx);
        } else {
            self.changed(cx);
        }
    }

    fn reveal_desktop_items(&mut self, paths: Vec<PathBuf>, properties: bool, cx: &mut Context<Self>) {
        let existing: Vec<PathBuf> = paths.into_iter().filter(|p| fsops::path_present(p)).collect();
        if existing.is_empty() {
            return;
        }
        let mut groups: Vec<(PathBuf, Vec<PathBuf>)> = Vec::new();
        for path in existing {
            let parent = path.parent().map(Path::to_path_buf).unwrap_or_else(|| path.clone());
            if let Some((_, items)) = groups.iter_mut().find(|(p, _)| *p == parent) {
                items.push(path);
            } else {
                groups.push((parent, vec![path]));
            }
        }
        for (i, (parent, items)) in groups.into_iter().enumerate() {
            if i == 0 {
                self.navigate(parent, cx);
            } else {
                self.new_tab_at(parent, cx);
            }
            self.pane_mut().select_paths(&items);
        }
        if properties {
            self.open_properties(cx);
        } else {
            self.changed(cx);
        }
    }

    // ----- devices -----------------------------------------------------------------------------

    /// Click on a device: open it, mounting first if needed.
    pub fn open_drive(&mut self, d: Drive, cx: &mut Context<Self>) {
        if d.mounted {
            self.navigate(d.path, cx);
        } else if let Some(dev) = d.device {
            self.mount_device(dev, cx);
        }
    }

    fn drive_name(&self, dev: &str) -> String {
        self.drives.iter().find(|d| d.device.as_deref() == Some(dev)).map(|d| d.name.to_string()).unwrap_or_else(|| dev.to_string())
    }

    pub fn mount_device(&mut self, dev: String, cx: &mut Context<Self>) {
        let name = self.drive_name(&dev);
        self.run_task(
            &format!("Mounting {name}…"),
            move || fsops::mount_device(&dev),
            |this, res, cx| {
                match res {
                    Ok(path) => {
                        this.drives = fsops::drives();
                        this.dev_sig = fsops::device_signature();
                        this.navigate(path, cx);
                    }
                    Err(e) => this.say(format!("Couldn't mount: {e}")),
                }
                this.changed(cx);
            },
            cx,
        );
    }

    /// Unmounts (and, for removable drives with `eject`, powers the disk off).
    pub fn unmount_device(&mut self, dev: String, eject: bool, cx: &mut Context<Self>) {
        let Some(d) = self.drives.iter().find(|d| d.device.as_deref() == Some(dev.as_str())).cloned() else { return };
        // Don't leave any pane sitting inside a mount that is about to disappear.
        let o = self.opts();
        for tab in &mut self.tabs {
            for pane in &mut tab.panes {
                if !d.path.as_os_str().is_empty() && pane.path.starts_with(&d.path) {
                    pane.search = None;
                    pane.path = fsops::home_page();
                    pane.reload(&o);
                }
            }
        }
        let parent = if eject { d.parent.clone() } else { None };
        let name = d.name.to_string();
        self.run_task(
            &format!("{} {name}…", if eject { "Ejecting" } else { "Unmounting" }),
            move || fsops::unmount_device(&dev, parent.as_deref()),
            move |this, res, cx| {
                this.say(match res {
                    Ok(()) if eject => format!("{name} can now be safely removed"),
                    Ok(()) => format!("Unmounted {name}"),
                    Err(e) => format!("Couldn't unmount {name}: {e}"),
                });
                this.drives = fsops::drives();
                this.dev_sig = fsops::device_signature();
                this.reload_all();
                this.changed(cx);
            },
            cx,
        );
    }

    // ----- accessors ---------------------------------------------------------------------------

    pub fn tab(&self) -> &Tab {
        &self.tabs[self.active]
    }
    pub fn tab_mut(&mut self) -> &mut Tab {
        &mut self.tabs[self.active]
    }
    pub fn pane(&self) -> &Pane {
        let t = self.tab();
        &t.panes[t.active_pane]
    }
    pub fn pane_mut(&mut self) -> &mut Pane {
        let t = self.tab_mut();
        let i = t.active_pane;
        &mut t.panes[i]
    }
    pub fn opts(&self) -> ViewOpts {
        self.cfg.opts()
    }

    pub fn changed(&mut self, cx: &mut Context<Self>) {
        self.update_preview();
        self.enrich_preview(cx);
        // Remember where we are for "open last folder at startup".
        let here = self.pane().path.clone();
        if !self.pane().in_archive() && self.pane().search.is_none() && self.cfg.last_path.as_ref() != Some(&here) {
            self.cfg.last_path = Some(here.clone());
        }
        self.remember_session();
        self.schedule_save(cx);
        if self.cfg.folders_panel && self.last_revealed.as_ref() != Some(&here) {
            self.reveal(&here);
            self.last_revealed = Some(here);
        }
        self.request_thumbs(cx);
        self.refresh_folder_sizes(cx);
        self.refresh_folder_counts(cx);
        self.refresh_git(cx);
        self.sync_watch();
        if self.search_reload {
            self.search_reload = false;
            self.rerun_active_searches(cx);
        }
        cx.notify();
    }

    pub fn layout(&self) -> ViewMode {
        self.layout_for_pane(self.tab().active_pane)
    }

    pub fn layout_for_pane(&self, pane_ix: usize) -> ViewMode {
        if self.cfg.view != ViewMode::Adaptive {
            return self.cfg.view;
        }
        let entries = self.tab().panes.get(pane_ix).map(|p| p.entries.as_slice()).unwrap_or(&[]);
        let files: Vec<_> = entries.iter().filter(|e| !e.is_dir).collect();
        if files.is_empty() {
            return ViewMode::Details;
        }
        let visual = files.iter().filter(|e| e.is_image || e.thumb_kind.is_some()).count();
        if visual * 2 >= files.len() { ViewMode::Grid } else { ViewMode::Details }
    }

    pub fn refresh_git(&mut self, cx: &mut Context<Self>) {
        if !self.cfg.git_status || fsops::is_home_page(&self.pane().path) {
            self.git = None;
            self.git_for = None;
            return;
        }
        let path = if self.pane().in_archive() {
            self.pane().path.parent().map(Path::to_path_buf).unwrap_or_else(|| self.pane().path.clone())
        } else {
            self.pane().path.clone()
        };
        if self.git_running {
            return;
        }
        if self.git_for.as_ref() == Some(&path) {
            return;
        }
        self.git_running = true;
        self.git_for = Some(path.clone());
        let want = path.clone();
        self.spawn_bg(
            move || fsops::git_snapshot(&path),
            move |this, info, cx| {
                this.git_running = false;
                if this.git_for.as_ref() == Some(&want) {
                    this.git = info;
                    cx.notify();
                } else {
                    this.refresh_git(cx);
                }
            },
            cx,
        );
    }

    pub fn toggle_check(&mut self, pane_ix: usize, ix: usize, cx: &mut Context<Self>) {
        self.check_consumed = true;
        self.row_consumed = true;
        self.leave_fields(cx);
        self.menu = None;
        self.tab_mut().active_pane = pane_ix;
        let p = self.pane_mut();
        if ix >= p.entries.len() {
            return;
        }
        p.toggle_ix(ix);
        self.changed(cx);
    }

    pub fn refresh_folder_sizes(&mut self, cx: &mut Context<Self>) {
        if !self.cfg.folder_sizes || self.folder_size_running {
            return;
        }
        let mut want = Vec::new();
        for tab in &self.tabs {
            for pane in &tab.panes {
                for e in &pane.entries {
                    if e.is_dir && !self.folder_sizes.contains_key(&e.path) {
                        want.push(e.path.clone());
                    }
                }
            }
        }
        if want.is_empty() {
            return;
        }
        self.folder_size_running = true;
        self.spawn_bg(
            move || {
                want.into_iter()
                    .map(|p| {
                        let (bytes, _) = fsops::total_size(std::slice::from_ref(&p));
                        (p, bytes)
                    })
                    .collect::<Vec<_>>()
            },
            |this, sizes, cx| {
                for (p, b) in sizes {
                    this.folder_sizes.insert(p, b);
                }
                this.folder_size_running = false;
                this.refresh_folder_sizes(cx);
                cx.notify();
            },
            cx,
        );
    }

    pub fn set_dialog(&mut self, dialog: Dialog) {
        self.dialog = Some(dialog);
        self.dialog_btn = usize::MAX;
        self.dialog_btn_count.set(0);
        self.dialog_btn_draw.set(0);
    }

    pub fn reload_all(&mut self) {
        let scrolls: Vec<Vec<gpui::Point<gpui::Pixels>>> = self
            .tabs
            .iter()
            .map(|tab| tab.panes.iter().map(|p| p.scroll.0.borrow().base_handle.offset()).collect())
            .collect();
        self.folder_children.clear();
        self.col_cache.clear();
        self.folder_sizes.clear();
        self.folder_counts.clear();
        self.git_for = None;
        let o = self.opts();
        let mut search = false;
        for tab in &mut self.tabs {
            for pane in &mut tab.panes {
                if pane.search.is_some() {
                    search = true;
                    continue;
                }
                pane.reload(&o);
            }
        }
        for (tab, offs) in self.tabs.iter().zip(scrolls) {
            for (pane, off) in tab.panes.iter().zip(offs) {
                pane.scroll.0.borrow().base_handle.set_offset(off);
            }
        }
        if search {
            self.search_reload = true;
        }
        if fsops::is_home_page(&self.pane().path) {
            self.recent = fsops::recent_files(12);
        }
        self.update_preview();
    }

    fn scroll_top(&self) {
        let p = self.pane();
        if !p.entries.is_empty() {
            p.scroll.scroll_to_item(0, ScrollStrategy::Top);
        }
    }

    pub fn say(&mut self, msg: impl Into<SharedString>) {
        self.status = Some(msg.into());
    }

    // ----- background tasks / operations --------------------------------------------------------

    pub fn begin_op(&mut self, title: &str, progress: Option<Arc<OpProgress>>, cx: &mut Context<Self>) -> u64 {
        let id = self.next_op;
        self.next_op += 1;
        self.ops.push(Operation { id, title: title.to_string().into(), progress: progress.clone(), state: OpState::Running });
        if self.ops.len() > 12 {
            if let Some(ix) = self.ops.iter().position(|o| !matches!(o.state, OpState::Running)) {
                self.ops.remove(ix);
            }
        }
        if progress.is_some() {
            self.status_center = true;
        }
        self.refresh_busy();
        self.start_ticker(cx);
        id
    }

    pub fn end_op(&mut self, id: u64, state: OpState) {
        if let Some(o) = self.ops.iter_mut().find(|o| o.id == id) {
            o.state = state;
        }
        self.refresh_busy();
    }

    fn refresh_busy(&mut self) {
        let running: Vec<&Operation> = self.ops.iter().filter(|o| matches!(o.state, OpState::Running)).collect();
        self.busy = match running.last() {
            Some(o) if running.len() == 1 => Some(o.title.clone()),
            Some(_) => Some(format!("{} operations running", running.len()).into()),
            None => None,
        };
    }

    /// Redraws a few times a second while something is running so progress bars move, and closes
    /// the status center shortly after the last operation finishes.
    fn start_ticker(&mut self, cx: &mut Context<Self>) {
        if self.ticker_running {
            return;
        }
        self.ticker_running = true;
        cx.spawn(async move |this, cx| {
            let mut idle_ticks = 0;
            loop {
                cx.background_executor().timer(Duration::from_millis(120)).await;
                let keep = this.update(cx, |this, cx| {
                    let running = this.ops.iter().any(|o| matches!(o.state, OpState::Running));
                    idle_ticks = if running { 0 } else { idle_ticks + 1 };
                    if idle_ticks > 20 {
                        let all_ok = this.ops.iter().all(|o| matches!(o.state, OpState::Done));
                        if all_ok {
                            this.status_center = false;
                        }
                        this.ticker_running = false;
                        cx.notify();
                        return false;
                    }
                    cx.notify();
                    true
                });
                if !matches!(keep, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
    }

    pub fn spawn_bg<T: Send + 'static>(
        &mut self,
        work: impl FnOnce() -> T + Send + 'static,
        done: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) {
        cx.notify();
        cx.spawn(async move |this, cx| {
            let out = cx.background_executor().spawn(async move { work() }).await;
            this.update(cx, |this, cx| done(this, out, cx)).ok();
        })
        .detach();
    }

    pub fn run_task<T: Send + 'static>(
        &mut self,
        label: &str,
        work: impl FnOnce() -> T + Send + 'static,
        done: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) {
        let id = self.begin_op(label, None, cx);
        self.spawn_bg(work, move |this, out, cx| {
            this.end_op(id, OpState::Done);
            done(this, out, cx);
        }, cx);
    }

    pub fn cancel_op(&mut self, id: u64) {
        if let Some(o) = self.ops.iter().find(|o| o.id == id) {
            if let Some(p) = &o.progress {
                p.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                p.set_paused(false);
            }
        }
    }

    pub fn toggle_pause_op(&mut self, id: u64) {
        if let Some(o) = self.ops.iter().find(|o| o.id == id) {
            if let Some(p) = &o.progress {
                p.set_paused(!p.paused());
            }
        }
    }

    fn push_undo(&mut self, action: Undo) {
        self.redo.clear();
        self.undo.push(action);
    }

    fn finish_pending_folder(&mut self, moved: bool) {
        let Some(folder) = self.pending_new_folder.take() else { return };
        if !moved {
            self.push_undo(Undo::Created(folder));
        }
    }

    pub fn cancel_merge_review(&mut self, cx: &mut Context<Self>) {
        self.dialog = None;
        self.finish_pending_folder(false);
        cx.notify();
    }

    fn remember_dir(&mut self, path: &Path) {
        if fsops::is_home_page(path) || !path.is_dir() {
            return;
        }
        self.cfg.recent_dirs.retain(|p| p != path);
        self.cfg.recent_dirs.insert(0, path.to_path_buf());
        self.cfg.recent_dirs.truncate(12);
    }

    // ----- navigation --------------------------------------------------------------------------

    pub fn navigate(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.navigate_loc(NavLoc::fs(path), cx);
    }

    pub fn open_crumb(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if path.is_file() && fsops::is_archive(&path) {
            self.navigate_loc(NavLoc { path, inner: Some(PathBuf::new()) }, cx);
        } else if let Some((archive, member)) = fsops::split_archive_member(&path) {
            self.navigate_loc(NavLoc { path: archive, inner: Some(member) }, cx);
        } else {
            self.navigate(path, cx);
        }
    }

    pub fn navigate_loc(&mut self, loc: NavLoc, cx: &mut Context<Self>) {
        self.leave_fields(cx);
        let left_settings = matches!(self.dialog.as_ref(), Some(Dialog::Settings));
        if left_settings {
            self.dialog = None;
        }
        if loc.path == self.pane().path && loc.inner == self.pane().archive_inner && self.pane().search.is_none() {
            if left_settings {
                cx.notify();
            }
            return;
        }
        self.cfg.apply_folder_view(&loc.path);
        let o = self.opts();
        let pane = self.pane_mut();
        let prev = pane.loc();
        pane.path = loc.path;
        pane.archive_inner = loc.inner;
        if prev != pane.loc() {
            pane.back.push(prev);
        }
        pane.forward.clear();
        pane.filter.clear();
        pane.type_filter = TypeFilter::All;
        pane.search = None;
        pane.clear_selection();
        pane.cursor = None;
        pane.reload(&o);
        self.status = None;
        let here = self.pane().path.clone();
        self.remember_dir(&here);
        if fsops::is_home_page(&here) {
            self.recent = fsops::recent_files(12);
        }
        self.scroll_top();
        self.changed(cx);
    }

    fn restore_loc(&mut self, loc: NavLoc, cx: &mut Context<Self>) {
        if matches!(self.dialog.as_ref(), Some(Dialog::Settings)) {
            self.dialog = None;
        }
        self.cfg.apply_folder_view(&loc.path);
        let o = self.opts();
        let pane = self.pane_mut();
        pane.path = loc.path;
        pane.archive_inner = loc.inner;
        pane.filter.clear();
        pane.type_filter = TypeFilter::All;
        pane.search = None;
        pane.clear_selection();
        pane.reload(&o);
        let here = self.pane().path.clone();
        self.remember_dir(&here);
        self.scroll_top();
        self.changed(cx);
    }

    pub fn go_back(&mut self, cx: &mut Context<Self>) {
        self.leave_fields(cx);
        if matches!(self.dialog.as_ref(), Some(Dialog::Settings)) {
            self.dialog = None;
            cx.notify();
            return;
        }
        let loc = {
            let pane = self.pane_mut();
            let Some(prev) = pane.back.pop() else { return };
            let cur = pane.loc();
            pane.forward.push(cur);
            prev
        };
        self.restore_loc(loc, cx);
    }

    pub fn go_forward(&mut self, cx: &mut Context<Self>) {
        self.leave_fields(cx);
        let loc = {
            let pane = self.pane_mut();
            let Some(next) = pane.forward.pop() else { return };
            let cur = pane.loc();
            pane.back.push(cur);
            next
        };
        self.restore_loc(loc, cx);
    }

    pub fn go_up(&mut self, cx: &mut Context<Self>) {
        self.leave_fields(cx);
        if let Some(inner) = self.pane().archive_inner.clone() {
            let archive = self.pane().path.clone();
            if inner.as_os_str().is_empty() {
                if let Some(parent) = archive.parent() {
                    self.navigate(parent.to_path_buf(), cx);
                    self.pane_mut().select_paths(&[archive]);
                    self.update_preview();
                }
            } else {
                let parent = inner.parent().map(Path::to_path_buf).unwrap_or_default();
                let select = archive.join(&inner);
                self.navigate_loc(NavLoc { path: archive, inner: Some(parent) }, cx);
                self.pane_mut().select_paths(&[select]);
                self.update_preview();
            }
            return;
        }
        let cur = self.pane().path.clone();
        if let Some(parent) = fsops::parent_of(&cur) {
            self.navigate(parent, cx);
            self.pane_mut().select_paths(&[cur]);
            self.update_preview();
        }
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.drives = fsops::drives();
        self.reset_thumb_jobs();
        self.reload_all();
        self.changed(cx);
    }

    pub fn reset_thumb_jobs(&mut self) {
        self.thumb_seen.clear();
        self.thumb_retry.clear();
    }

    /// Lets rewritten or newly finished files retry thumbnail generation.
    pub fn forget_missing_thumbs(&mut self) {
        let mut missing = HashSet::new();
        let mut current = HashMap::new();
        for tab in &self.tabs {
            for pane in &tab.panes {
                for e in &pane.entries {
                    current.insert(e.path.clone(), (e.modified, e.size));
                    let video_needs_strip = e.thumb_kind == Some(fsops::ThumbKind::Video)
                        && !fsops::video_large_thumb_ready(&e.path, e.modified);
                    if (e.thumb.is_none() || video_needs_strip) && e.thumb_kind.is_some() {
                        missing.insert(e.path.clone());
                    }
                }
            }
        }
        if !self.thumb_running {
            self.thumb_seen.retain(|p| !missing.contains(p));
        }
        self.thumb_retry.retain(|path, (_, _, modified, size)| {
            current.get(path).is_some_and(|(m, s)| m == modified && s == size)
        });
    }

    fn invalidate_size_caches(&mut self, dirty: &HashSet<PathBuf>) {
        for path in dirty {
            let mut cursor = path.clone();
            loop {
                self.folder_sizes.remove(&cursor);
                self.folder_counts.remove(&cursor);
                if !cursor.pop() {
                    break;
                }
            }
        }
    }

    /// GPUI keys decoded images by path, so a rewritten file can keep the old pixels until restart.
    fn bust_preview_images(&mut self, dirty: &HashSet<PathBuf>, cx: &mut Context<Self>) {
        let mut paths: Vec<PathBuf> = dirty.iter().cloned().collect();
        if let Some(img) = self.preview.as_ref().and_then(|p| p.image.clone()) {
            paths.push(img);
        }
        for tab in &self.tabs {
            for pane in &tab.panes {
                for e in &pane.entries {
                    if dirty.contains(&e.path) || e.path.parent().is_some_and(|p| dirty.contains(p)) {
                        if let Some(th) = &e.thumb {
                            paths.push(th.to_path_buf());
                        }
                        if e.is_image {
                            paths.push(e.path.clone());
                        }
                        if e.is_dir {
                            for slot in 0..4 {
                                if let Some(th) = e.folder_previews.get(slot) {
                                    paths.push(th.to_path_buf());
                                }
                            }
                        }
                    }
                }
            }
        }
        for path in paths {
            gpui::ImageSource::from(path.as_path()).remove_asset(cx);
        }
        let selected = self.pane().selected_paths();
        if selected.iter().any(|p| dirty.contains(p) || p.parent().is_some_and(|d| dirty.contains(d))) {
            self.update_preview();
            self.enrich_preview(cx);
        }
    }

    fn rerun_active_searches(&mut self, cx: &mut Context<Self>) {
        let mut jobs = Vec::new();
        for (t, tab) in self.tabs.iter().enumerate() {
            for (p, pane) in tab.panes.iter().enumerate() {
                let Some(info) = pane.search.as_ref() else { continue };
                if info.running || pane.in_archive() {
                    continue;
                }
                jobs.push((t, p, pane.path.clone(), info.kind.clone()));
            }
        }
        for (t, p, root, kind) in jobs {
            self.rerun_search(t, p, root, kind, cx);
        }
    }

    fn refresh_dirty_searches(&mut self, dirty: &HashSet<PathBuf>, cx: &mut Context<Self>) {
        let mut jobs = Vec::new();
        for (t, tab) in self.tabs.iter().enumerate() {
            for (p, pane) in tab.panes.iter().enumerate() {
                let Some(info) = pane.search.as_ref() else { continue };
                if info.running || pane.in_archive() {
                    continue;
                }
                let root = pane.path.clone();
                if dirty.iter().any(|d| d.starts_with(&root) || root.starts_with(d)) {
                    jobs.push((t, p, root, info.kind.clone()));
                }
            }
        }
        for (t, p, root, kind) in jobs {
            self.rerun_search(t, p, root, kind, cx);
        }
    }

    fn rerun_search(&mut self, t: usize, p: usize, root: PathBuf, kind: SearchKind, cx: &mut Context<Self>) {
        let o = self.opts();
        if let Some(pane) = self.tabs.get_mut(t).and_then(|tab| tab.panes.get_mut(p)) {
            if let Some(s) = pane.search.as_mut() {
                s.running = true;
            }
        }
        let root2 = root.clone();
        self.run_task(
            "Searching…",
            move || fsops::search(root, kind, o.show_hidden, o.show_tags, 5000),
            move |this, mut results, cx| {
                fsops::sort(&mut results, o.sort_key, o.sort_asc, o.folders_first, o.hidden_last);
                if let Some(pane) = this.tabs.get_mut(t).and_then(|tab| tab.panes.get_mut(p)) {
                    if pane.path == root2 && pane.search.is_some() {
                        pane.entries = results;
                        pane.rebuild_visual(o.group_by, pane.list_cols.max(1));
                        if let Some(s) = pane.search.as_mut() {
                            s.running = false;
                        }
                    }
                }
                this.changed(cx);
            },
            cx,
        );
    }

    pub fn open_entry(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(e) = self.pane().entries.get(ix) else { return };
        let (path, is_dir, name) = (e.path.clone(), e.is_dir, e.name.to_string());
        if self.pane().in_archive() {
            if is_dir {
                let inner = self.pane().archive_inner.clone().unwrap_or_default().join(&name);
                let archive = self.pane().path.clone();
                self.navigate_loc(NavLoc { path: archive, inner: Some(inner) }, cx);
            } else {
                self.open_archive_member(path, cx);
            }
            return;
        }
        if is_dir {
            self.navigate(path, cx);
        } else if fsops::is_archive(&path) && path.is_file() && self.cfg.browse_archives {
            self.navigate_loc(NavLoc { path, inner: Some(PathBuf::new()) }, cx);
        } else {
            fsops::record_recent(&path);
            cx.open_with_system(&path);
        }
    }

    fn open_archive_member(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let Some((archive, member)) = fsops::split_archive_member(&path) else {
            self.say("Couldn't open this archive item");
            return;
        };
        let (archive2, member2) = (archive.clone(), member.clone());
        self.run_task(
            "Opening from archive…",
            move || fsops::extract_archive_file(&archive, &member),
            move |this, res, cx| {
                match res {
                    Ok(out) => {
                        if let Ok(modified) = fs::metadata(&out).and_then(|meta| meta.modified()) {
                            this.archive_opens.retain(|open| open.2 != out);
                            this.archive_opens.push((archive2, member2, out.clone(), modified));
                        }
                        this.say("Opened from the archive. Saving the file will offer to update the archive.");
                        cx.open_with_system(&out);
                    }
                    Err(e) => this.say(e),
                }
                this.changed(cx);
            },
            cx,
        );
    }

    pub fn open_recent(&mut self, ix: usize, cx: &mut Context<Self>) {
        if let Some(e) = self.recent.get(ix) {
            let p = e.path.clone();
            fsops::record_recent(&p);
            cx.open_with_system(&p);
            self.recent = fsops::recent_files(12);
            cx.notify();
        }
    }

    pub fn open_selected(&mut self, cx: &mut Context<Self>) {
        let sel = self.pane().selected_entries();
        match sel.as_slice() {
            [] => {}
            [one] => {
                if let Some(ix) = self.pane().index_of(&one.path) {
                    self.open_entry(ix, cx);
                }
            }
            many => {
                let mut folders = Vec::new();
                let mut files = Vec::new();
                for e in many {
                    if e.is_dir {
                        folders.push(e.path.clone());
                    } else {
                        files.push(e.path.clone());
                    }
                }
                for p in files {
                    cx.open_with_system(&p);
                }
                for path in folders {
                    self.new_tab_at(path, cx);
                }
            }
        }
    }

    pub fn navigate_str(&mut self, text: &str, cx: &mut Context<Self>) {
        let t = text.trim();
        if fsops::is_remote_uri(t) {
            self.connect_remote(t.to_string(), cx);
            return;
        }
        let path = if t == "~" {
            fsops::home_dir()
        } else if let Some(rest) = t.strip_prefix("~/") {
            fsops::home_dir().join(rest)
        } else {
            PathBuf::from(t)
        };
        if path.is_dir() {
            self.navigate(path, cx);
        } else if path.is_file() && fsops::is_archive(&path) && self.cfg.browse_archives {
            self.navigate_loc(NavLoc { path, inner: Some(PathBuf::new()) }, cx);
        } else if path.is_file() {
            if let Some(parent) = path.parent() {
                self.navigate(parent.to_path_buf(), cx);
                self.pane_mut().select_paths(&[path]);
                self.changed(cx);
            }
        } else {
            self.say(format!("\"{t}\" isn't a folder"));
        }
    }

    // ----- selection ---------------------------------------------------------------------------

    /// True while a menu is open, and for a moment after it closes, so the same click
    /// cannot fall through onto the file listing.
    pub fn menu_blocks_listing(&self) -> bool {
        self.menu.is_some()
            || self
                .menu_closed_at
                .is_some_and(|at| at.elapsed() < Duration::from_millis(250))
    }

    pub fn note_menu_closed(&mut self) {
        self.menu = None;
        self.menu_closed_at = Some(Instant::now());
    }

    pub fn click_row(&mut self, pane_ix: usize, ix: usize, mods: Modifiers, count: usize, cx: &mut Context<Self>) {
        if self.menu_blocks_listing() {
            self.row_consumed = true;
            return;
        }
        if self.check_consumed {
            self.check_consumed = false;
            return;
        }
        self.row_consumed = true;
        self.leave_fields(cx);
        self.menu = None;
        self.tab_mut().active_pane = pane_ix;
        let columns_dir = self.layout() == ViewMode::Columns
            && self.pane().entries.get(ix).is_some_and(|e| e.is_dir);
        let single = self.cfg.single_click || columns_dir;
        let recently_opened = self.last_open.is_some_and(|t| t.elapsed().as_millis() < 450);
        let p = self.pane_mut();
        if ix >= p.entries.len() {
            return;
        }
        if mods.shift {
            let a = p.anchor.as_ref().and_then(|path| p.index_of(path)).unwrap_or(ix);
            p.select_range(a, ix, mods.control);
        } else if mods.control {
            p.toggle_ix(ix);
        } else if single || count >= 2 {
            // A habitual double-click in single-click mode must not also open whatever ends up
            // under the cursor after the first click navigated away.
            if single && recently_opened {
                return;
            }
            p.select_only(ix);
            self.last_open = Some(Instant::now());
            self.open_entry(ix, cx);
            return;
        } else {
            p.select_only(ix);
        }
        self.changed(cx);
    }

    pub fn clear_selection(&mut self, cx: &mut Context<Self>) {
        self.pane_mut().clear_selection();
        self.changed(cx);
    }

    /// `delta` is in items; the caller passes the column count for vertical moves in grid view.
    pub fn move_cursor(&mut self, delta: isize, extend: bool, cx: &mut Context<Self>) {
        let grid = matches!(self.layout(), ViewMode::Grid | ViewMode::List | ViewMode::Cards);
        let cols = self.grid_cols.max(1);
        let p = self.pane_mut();
        let n = p.entries.len();
        if n == 0 {
            return;
        }
        let next = match p.cursor_index() {
            None => if delta > 0 { 0 } else { n - 1 },
            Some(c) => (c as isize + delta).clamp(0, n as isize - 1) as usize,
        };
        if extend {
            let a = p.anchor.as_ref().and_then(|path| p.index_of(path)).or(p.cursor_index()).unwrap_or(next);
            if p.anchor.is_none() {
                p.anchor = p.path_at(a);
            }
            p.select_range(a, next, false);
        } else {
            p.select_only(next);
        }
        p.cursor = p.path_at(next);
        let row = p.visual_row_of(next);
        let _ = (grid, cols);
        p.scroll.scroll_to_item(row, ScrollStrategy::Nearest);
        self.changed(cx);
    }

    pub fn move_vertical(&mut self, dir: isize, extend: bool, cx: &mut Context<Self>) {
        let step = if matches!(self.layout(), ViewMode::Grid | ViewMode::List | ViewMode::Cards) { self.grid_cols.max(1) as isize } else { 1 };
        self.move_cursor(dir * step, extend, cx);
    }

    pub fn move_horizontal(&mut self, dir: isize, cx: &mut Context<Self>) {
        match self.layout() {
            ViewMode::Grid | ViewMode::List | ViewMode::Cards => self.move_cursor(dir, false, cx),
            ViewMode::Columns => {
                if dir < 0 {
                    self.go_up(cx);
                } else if let Some(ix) = self.pane().cursor_index().filter(|i| self.pane().entries.get(*i).is_some_and(|e| e.is_dir)) {
                    self.open_entry(ix, cx);
                }
            }
            ViewMode::Details | ViewMode::Adaptive => {}
        }
    }

    pub fn select_edge(&mut self, last: bool, cx: &mut Context<Self>) {
        let n = self.pane().entries.len();
        if n == 0 {
            return;
        }
        let ix = if last { n - 1 } else { 0 };
        let cols = match self.layout() {
            ViewMode::Grid | ViewMode::List | ViewMode::Cards => self.grid_cols.max(1),
            _ => 1,
        };
        let group = self.cfg.group_by;
        let p = self.pane_mut();
        p.list_cols = cols;
        p.rebuild_visual(group, cols);
        p.select_only(ix);
        let row = p.visual_row_of(ix);
        p.scroll.scroll_to_item(row, ScrollStrategy::Nearest);
        self.changed(cx);
    }

    pub fn select_all(&mut self, cx: &mut Context<Self>) {
        let p = self.pane_mut();
        p.select_all_visible();
        self.changed(cx);
    }

    // ----- clipboard & transfers ---------------------------------------------------------------

    pub fn copy_selection(&mut self, cut: bool, cx: &mut Context<Self>) {
        let paths = self.pane().selected_paths();
        if paths.is_empty() {
            return;
        }
        let text = paths.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join("\n");
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        fsops::set_file_clipboard(&paths, cut);
        self.say(format!("{} {} item{}", if cut { "Cut" } else { "Copied" }, paths.len(), plural(paths.len())));
        self.clipboard = Some((paths, cut));
        cx.notify();
    }

    pub fn copy_uri(&mut self, cx: &mut Context<Self>) {
        let paths = self.pane().selected_paths();
        let text = if paths.is_empty() {
            fsops::file_uri(&self.pane().path)
        } else {
            paths.iter().map(|p| fsops::file_uri(p)).collect::<Vec<_>>().join("\n")
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.say("Copied file URI");
        cx.notify();
    }

    pub fn duplicate_selected(&mut self, cx: &mut Context<Self>) {
        let paths = self.pane().selected_paths();
        if paths.is_empty() {
            return;
        }
        self.run_task(
            "Duplicating…",
            move || {
                let mut created = Vec::new();
                for p in &paths {
                    created.push(fsops::duplicate_path(p)?);
                }
                Ok::<_, String>(created)
            },
            |this, res, cx| {
                match res {
                    Ok(created) => {
                        this.push_undo(Undo::Copied(created.clone()));
                        this.reload_all();
                        this.pane_mut().select_paths(&created);
                        this.say(format!("Duplicated {} item{}", created.len(), plural(created.len())));
                    }
                    Err(e) => this.say(e),
                }
                this.changed(cx);
            },
            cx,
        );
    }

    pub fn pick_folder(&mut self, cx: &mut Context<Self>) {
        let items: Vec<_> = self.pane().selected_paths().into_iter().filter(|p| fsops::is_archive(p)).collect();
        if items.is_empty() {
            return;
        }
        let dest = if fsops::is_home_page(&self.pane().path) { fsops::home_dir() } else { self.pane().path.clone() };
        self.set_dialog(Dialog::PickFolder {
            title: "Extract to".into(),
            folders: fsops::list_subfolders(&dest),
            dest,
            items,
            cut: false,
            extract: true,
        });
        cx.notify();
    }

    pub fn pick_folder_enter(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if let Some(Dialog::PickFolder { dest, folders, .. }) = &mut self.dialog {
            *dest = path;
            *folders = fsops::list_subfolders(dest);
        }
        cx.notify();
    }

    pub fn pick_folder_up(&mut self, cx: &mut Context<Self>) {
        if let Some(Dialog::PickFolder { dest, folders, .. }) = &mut self.dialog {
            if let Some(parent) = dest.parent() {
                *dest = parent.to_path_buf();
                *folders = fsops::list_subfolders(dest);
            }
        }
        cx.notify();
    }

    pub fn pick_folder_confirm(&mut self, cx: &mut Context<Self>) {
        let Some(Dialog::PickFolder { dest, items, cut, extract, .. }) = self.dialog.as_ref() else { return };
        let dest = dest.clone();
        let items = items.clone();
        let cut = *cut;
        let extract = *extract;
        self.dialog = None;
        if items.is_empty() {
            return;
        }
        if !extract {
            self.transfer_to(items, dest, cut, cx);
            return;
        }
        self.run_task(
            "Extracting…",
            move || {
                let mut out = Vec::new();
                for archive in &items {
                    out.push(fsops::extract_to(archive, &dest)?);
                }
                Ok::<_, String>(out)
            },
            |this, res, cx| {
                match res {
                    Ok(outs) => {
                        for out in &outs {
                            this.push_undo(Undo::Created(out.clone()));
                        }
                        this.say(if outs.len() == 1 {
                            format!("Extracted to {}", outs[0].display())
                        } else {
                            format!("Extracted {} archives", outs.len())
                        });
                        this.reload_all();
                    }
                    Err(e) => this.say(e),
                }
                this.changed(cx);
            },
            cx,
        );
    }

    pub fn paste_into(&mut self, dest: PathBuf, cx: &mut Context<Self>) {
        if dest.is_file() && !fsops::is_archive(&dest) {
            return;
        }
        let Some((items, cut)) = self.paste_clipboard() else {
            self.say("Nothing to paste");
            cx.notify();
            return;
        };
        self.transfer_to(items, dest, cut, cx);
    }

    pub fn open_containing(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.pane().selected_paths().into_iter().next() else { return };
        let Some(parent) = path.parent().map(Path::to_path_buf) else { return };
        self.navigate(parent, cx);
        self.pane_mut().select_paths(&[path]);
        self.changed(cx);
    }

    pub fn open_new_window_selected(&mut self, cx: &mut Context<Self>) {
        let path = self
            .pane()
            .selected_entries()
            .into_iter()
            .find(|e| e.is_dir)
            .map(|e| e.path.clone())
            .unwrap_or_else(|| self.pane().path.clone());
        crate::open_files_window(vec![path], self.cfg.window_background(), cx);
    }

    pub fn run_selected(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.pane().selected_paths().into_iter().next() else { return };
        if let Err(e) = fsops::run_path(&path) {
            self.say(e);
        }
        cx.notify();
    }

    pub fn run_selected_in_terminal(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.pane().selected_paths().into_iter().next() else { return };
        let pref = self.cfg.preferred_terminal.clone();
        if let Err(e) = fsops::run_in_terminal(&path, Some(pref.as_str()).filter(|s| !s.is_empty())) {
            self.say(e);
        }
        cx.notify();
    }

    pub fn mount_selected_iso(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.pane().selected_paths().into_iter().find(|p| fsops::is_iso(p)) else { return };
        self.run_task(
            "Mounting ISO…",
            move || fsops::mount_iso(&path),
            |this, res, cx| {
                match res {
                    Ok(mount) => {
                        this.drives = fsops::drives();
                        if mount.is_dir() {
                            this.navigate(mount, cx);
                        } else {
                            this.say("ISO mounted");
                        }
                    }
                    Err(e) => this.say(e),
                }
                this.changed(cx);
            },
            cx,
        );
    }

    pub fn make_selected_executable(&mut self, cx: &mut Context<Self>) {
        let paths: Vec<_> = self.pane().selected_paths().into_iter().filter(|p| p.is_file()).collect();
        for p in &paths {
            if let Err(e) = fsops::make_executable(p) {
                self.say(e);
                cx.notify();
                return;
            }
        }
        self.say("Marked as executable");
        self.reload_all();
        self.changed(cx);
    }

    pub fn open_link_target(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.pane().selected_paths().into_iter().next() else { return };
        let Ok(target) = fs::read_link(&path) else {
            self.say("This item is not a link");
            return;
        };
        let target = if target.is_absolute() { target } else { path.parent().unwrap_or(Path::new("/")).join(target) };
        if target.is_dir() {
            self.navigate(target, cx);
        } else if let Some(parent) = target.parent() {
            self.navigate(parent.to_path_buf(), cx);
            self.pane_mut().select_paths(&[target]);
            self.changed(cx);
        }
    }

    pub fn invert_selection(&mut self, cx: &mut Context<Self>) {
        let p = self.pane_mut();
        p.invert_visible();
        self.changed(cx);
    }

    pub fn share_bluetooth(&mut self, cx: &mut Context<Self>) {
        let paths = self.pane().selected_paths();
        let Some(bin) = fsops::bluetooth_send_tool() else {
            self.say("No Bluetooth send tool found");
            cx.notify();
            return;
        };
        let mut cmd = crate::cmd::Command::new(bin);
        for p in &paths {
            cmd.arg(p);
        }
        if cmd.spawn().is_err() {
            self.say(format!("Couldn't start {bin}"));
        }
        cx.notify();
    }

    pub fn share_email(&mut self, cx: &mut Context<Self>) {
        let paths = self.pane().selected_paths();
        if !fsops::has_tool("xdg-email") {
            self.say("xdg-email is not installed");
            cx.notify();
            return;
        }
        let mut cmd = crate::cmd::Command::new("xdg-email");
        for p in &paths {
            cmd.arg("--attach").arg(p);
        }
        if cmd.spawn().is_err() {
            self.say("Couldn't start the mail app");
        }
        cx.notify();
    }

    pub fn set_default_app_selected(&mut self, cx: &mut Context<Self>) {
        let files: Vec<PathBuf> = self.pane().selected_paths().into_iter().filter(|p| p.is_file()).collect();
        let Some(path) = files.first().cloned() else {
            self.say("Select a file to choose its default app");
            cx.notify();
            return;
        };
        let mime = fsops::mime_for(&path);
        if files.iter().any(|p| fsops::mime_for(p) != mime) {
            self.say("Select files of one type to set a default app");
            cx.notify();
            return;
        }
        let apps = fsops::apps_for_paths(&files);
        if apps.is_empty() {
            self.say("No app is associated with this file type");
            cx.notify();
            return;
        }
        self.set_dialog(Dialog::PickDefaultApp { path, apps });
        cx.notify();
    }

    pub fn apply_default_app(&mut self, path: PathBuf, app: fsops::AppInfo, cx: &mut Context<Self>) {
        match fsops::set_default_app(&path, &app.id) {
            Ok(()) => self.say(format!("{} is now the default for {}", app.name, fsops::mime_for(&path))),
            Err(e) => self.say(e),
        }
        cx.notify();
    }

    pub fn refresh_folder_counts(&mut self, cx: &mut Context<Self>) {
        if !self.cfg.folder_counts || self.folder_count_running {
            return;
        }
        let mut want = Vec::new();
        for tab in &self.tabs {
            for pane in &tab.panes {
                for e in &pane.entries {
                    if e.is_dir && !self.folder_counts.contains_key(&e.path) {
                        want.push(e.path.clone());
                    }
                }
            }
        }
        if want.is_empty() {
            return;
        }
        self.folder_count_running = true;
        self.spawn_bg(
            move || want.into_iter().map(|p| {
                let n = fsops::folder_item_count(&p);
                (p, n)
            }).collect::<Vec<_>>(),
            |this, counts, cx| {
                for (p, n) in counts {
                    this.folder_counts.insert(p, n);
                }
                this.folder_count_running = false;
                this.refresh_folder_counts(cx);
                cx.notify();
            },
            cx,
        );
    }

    pub fn remember_window_bounds(&mut self, x: i32, y: i32, w: u32, h: u32) -> bool {
        if !self.cfg.remember_window {
            return false;
        }
        if self.cfg.win_x == Some(x) && self.cfg.win_y == Some(y) && self.cfg.win_w == Some(w) && self.cfg.win_h == Some(h) {
            return false;
        }
        self.cfg.win_x = Some(x);
        self.cfg.win_y = Some(y);
        self.cfg.win_w = Some(w);
        self.cfg.win_h = Some(h);
        true
    }

    /// Writes settings shortly after the last change, so clicks and resizes do not hit the disk.
    pub fn schedule_save(&mut self, cx: &mut Context<Self>) {
        if self.cfg_save_pending {
            return;
        }
        self.cfg_save_pending = true;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(450)).await;
            let _ = this.update(cx, |this, _| {
                this.cfg_save_pending = false;
                this.cfg.save();
            });
        })
        .detach();
    }

    pub fn flush_save(&mut self) {
        self.cfg_save_pending = false;
        self.cfg.save();
    }

    pub fn transfer_running(&self) -> bool {
        self.ops.iter().any(|o| matches!(o.state, OpState::Running) && o.progress.is_some())
    }

    pub fn cancel_transfers(&mut self) {
        for op in &self.ops {
            if matches!(op.state, OpState::Running) {
                if let Some(progress) = &op.progress {
                    progress.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                }
            }
        }
    }

    /// Ctrl+Q and the window close button both come here. A running copy or move
    /// asks first, because quitting mid-transfer can leave a partial folder.
    pub fn request_quit(&mut self, window: &mut gpui::Window, cx: &mut Context<Self>) {
        if self.transfer_running() && !self.allow_close {
            self.set_dialog(Dialog::ConfirmQuitTransfer);
            cx.notify();
            return;
        }
        if !self.allow_close && self.cfg.confirm_close_tabs && self.tabs.len() > 1 {
            self.set_dialog(Dialog::ConfirmClose);
            cx.notify();
            return;
        }
        self.flush_save();
        window.remove_window();
    }

    pub fn reset_settings_page(&mut self, cx: &mut Context<Self>) {
        let defaults = Config::defaults();
        match self.settings_page {
            0 => {
                self.cfg.single_click = defaults.single_click;
                self.cfg.thumbnails = defaults.thumbnails;
                self.cfg.folder_previews = defaults.folder_previews;
                self.cfg.show_hidden = defaults.show_hidden;
                self.cfg.folders_first = defaults.folders_first;
                self.cfg.show_extensions = defaults.show_extensions;
                self.cfg.relative_dates = defaults.relative_dates;
                self.cfg.show_quick = defaults.show_quick;
                self.cfg.show_recent = defaults.show_recent;
                self.cfg.tags = defaults.tags;
                self.cfg.search_everywhere_default = defaults.search_everywhere_default;
                self.cfg.folder_counts = defaults.folder_counts;
                self.cfg.dblclick_up = defaults.dblclick_up;
                self.cfg.middle_click_tab = defaults.middle_click_tab;
            }
            1 => {
                self.cfg.sync_views = defaults.sync_views;
                self.cfg.group_by = defaults.group_by;
                self.cfg.grid_icon = defaults.grid_icon;
                self.cfg.list_icon = defaults.list_icon;
                self.cfg.density = defaults.density;
                self.cfg.checkboxes = defaults.checkboxes;
                self.cfg.status_bar = defaults.status_bar;
                self.cfg.folders_panel = defaults.folders_panel;
                self.cfg.show_places = defaults.show_places;
                self.cfg.show_devices = defaults.show_devices;
                self.cfg.show_trash = defaults.show_trash;
                self.cfg.show_command_bar = defaults.show_command_bar;
                self.cfg.hide_single_tab = defaults.hide_single_tab;
                self.cfg.address_breadcrumbs = defaults.address_breadcrumbs;
                self.cfg.sidebar_width = defaults.sidebar_width;
                self.cfg.status_counts = defaults.status_counts;
                self.cfg.status_selection = defaults.status_selection;
                self.cfg.status_free = defaults.status_free;
                self.cfg.grid_sizes = defaults.grid_sizes;
            }
            2 => {
                self.cfg.confirm_delete = defaults.confirm_delete;
                self.cfg.confirm_trash = defaults.confirm_trash;
                self.cfg.startup = defaults.startup;
                self.cfg.restore_session = defaults.restore_session;
                self.cfg.folder_sizes = defaults.folder_sizes;
                self.cfg.browse_archives = defaults.browse_archives;
                self.cfg.confirm_close_tabs = defaults.confirm_close_tabs;
                self.cfg.remember_window = defaults.remember_window;
                self.cfg.confirm_replace = defaults.confirm_replace;
                self.cfg.verify_copy = defaults.verify_copy;
            }
            3 => {
                self.cfg.theme = defaults.theme;
                self.cfg.animations = defaults.animations;
                self.cfg.anim_speed = defaults.anim_speed;
                self.cfg.transparency = defaults.transparency;
                self.cfg.backdrop = defaults.backdrop;
                self.cfg.opacity = defaults.opacity;
                self.cfg.content_opacity = defaults.content_opacity;
                self.cfg.menu_opacity = defaults.menu_opacity;
                self.cfg.ui_text = defaults.ui_text;
            }
            4 => {
                self.cfg.menu_open_with = defaults.menu_open_with;
                self.cfg.menu_media = defaults.menu_media;
                self.cfg.menu_image = defaults.menu_image;
                self.cfg.menu_checksums = defaults.menu_checksums;
                self.cfg.menu_copy_name = defaults.menu_copy_name;
                self.cfg.menu_copy_path = defaults.menu_copy_path;
                self.cfg.menu_terminal = defaults.menu_terminal;
                self.cfg.menu_editor = defaults.menu_editor;
                self.cfg.menu_share = defaults.menu_share;
                self.cfg.menu_compress = defaults.menu_compress;
                self.cfg.menu_delete = defaults.menu_delete;
                self.cfg.menu_hex = defaults.menu_hex;
                self.cfg.menu_duplicate = defaults.menu_duplicate;
                self.cfg.menu_run = defaults.menu_run;
                self.cfg.menu_mount = defaults.menu_mount;
                self.cfg.menu_exec = defaults.menu_exec;
                self.cfg.menu_copy_uri = defaults.menu_copy_uri;
                self.cfg.menu_email = defaults.menu_email;
            }
            5 => {
                self.cfg.show_network = defaults.show_network;
                self.cfg.default_file_manager = defaults.default_file_manager;
                self.cfg.git_status = defaults.git_status;
                self.cfg.preferred_terminal = defaults.preferred_terminal;
                self.cfg.preferred_editor = defaults.preferred_editor;
            }
            6 => self.cfg.shortcuts.clear(),
            _ => {}
        }
        self.after_cfg_change(cx);
    }

    pub fn ask_reset_all_settings(&mut self, cx: &mut Context<Self>) {
        self.confirm_reset = Some(ResetAsk::Settings);
        cx.notify();
    }

    pub fn ask_reset_all_shortcuts(&mut self, cx: &mut Context<Self>) {
        self.confirm_reset = Some(ResetAsk::Shortcuts);
        cx.notify();
    }

    pub fn cancel_reset(&mut self, cx: &mut Context<Self>) {
        self.confirm_reset = None;
        cx.notify();
    }

    pub fn confirm_reset_now(&mut self, cx: &mut Context<Self>) {
        match self.confirm_reset.take() {
            Some(ResetAsk::Shortcuts) => {
                self.cfg.shortcuts.clear();
                self.shortcut_edit = None;
                self.cfg.save();
                crate::bind_app_keys(cx, &self.cfg);
                cx.notify();
            }
            Some(ResetAsk::Settings) | None => self.reset_all_settings(cx),
        }
    }

    pub fn reset_all_settings(&mut self, cx: &mut Context<Self>) {
        let pins = self.cfg.pins.clone();
        let last = self.cfg.last_path.clone();
        let places = self.cfg.network_places.clone();
        self.cfg = Config::defaults();
        self.cfg.pins = pins;
        self.cfg.last_path = last;
        self.cfg.network_places = places;
        self.confirm_reset = None;
        self.after_cfg_change(cx);
    }

    pub fn apply_menu_preset(&mut self, power: bool, cx: &mut Context<Self>) {
        if power {
            self.cfg.apply_power_menu();
        } else {
            self.cfg.apply_simple_menu();
        }
        self.after_cfg_change(cx);
    }

    pub fn export_settings(&mut self, cx: &mut Context<Self>) {
        let text = self.cfg.encode();
        match pick_save_path("kfiles-settings.conf") {
            PickPath::Path(path) => match fs::write(&path, text) {
                Ok(()) => self.say(format!("Exported settings to {}", path.display())),
                Err(e) => self.say(format!("Couldn't export settings: {e}")),
            },
            PickPath::Cancelled => self.say("Export cancelled"),
            PickPath::Missing => self.say("Couldn't export settings: install kdialog or zenity"),
        }
        cx.notify();
    }

    pub fn import_settings(&mut self, cx: &mut Context<Self>) {
        let path = match pick_open_path() {
            PickPath::Path(path) => path,
            PickPath::Cancelled => {
                self.say("Import cancelled");
                cx.notify();
                return;
            }
            PickPath::Missing => {
                self.say("Couldn't import settings: install kdialog or zenity");
                cx.notify();
                return;
            }
        };
        match fs::read_to_string(&path) {
            Ok(raw) if !Config::is_settings(&raw) => {
                self.say("That file is not kfiles settings");
            }
            Ok(raw) => {
                let win = (self.cfg.win_x, self.cfg.win_y, self.cfg.win_w, self.cfg.win_h);
                self.cfg = Config::parse(&raw);
                self.cfg.win_x = win.0;
                self.cfg.win_y = win.1;
                self.cfg.win_w = win.2;
                self.cfg.win_h = win.3;
                crate::bind_app_keys(cx, &self.cfg);
                self.after_cfg_change(cx);
                self.say(format!("Imported settings from {}", path.display()));
            }
            Err(e) => self.say(format!("Couldn't import settings: {e}")),
        }
        cx.notify();
    }

    pub fn copy_path(&mut self, cx: &mut Context<Self>) {
        let paths = self.pane().selected_paths();
        let text = if paths.is_empty() {
            self.pane().path.display().to_string()
        } else {
            paths.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join("\n")
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.say("Copied path to clipboard");
        cx.notify();
    }

    pub fn paste(&mut self, cx: &mut Context<Self>) {
        if self.pane().in_trash() || fsops::is_home_page(&self.pane().path) {
            return;
        }
        let Some((items, cut)) = self.paste_clipboard() else {
            self.say("Nothing to paste");
            cx.notify();
            return;
        };
        let dest = self.pane().path.clone();
        self.transfer_to(items, dest, cut, cx);
    }

    /// System clipboard wins for the file list. On X11 a cut is published only as
    /// text/uri-list, which reads back as a copy, so keep the local cut flag when
    /// the paths are the ones this window just cut.
    fn paste_clipboard(&self) -> Option<(Vec<PathBuf>, bool)> {
        match (fsops::get_file_clipboard(), self.clipboard.clone()) {
            (Some((paths, cut)), Some((local, local_cut))) if paths == local => Some((paths, cut || local_cut)),
            (Some(system), _) => Some(system),
            (None, local) => local,
        }
    }

    /// Entry point for paste / drop / copy-to-other-pane. Asks what to do if names clash.
    pub fn transfer_to(&mut self, items: Vec<PathBuf>, dest: PathBuf, cut: bool, cx: &mut Context<Self>) {
        if let Some((archive, inner)) = archive_drop_target(&dest, self.pane()) {
            self.add_into_archive(items, archive, inner, cx);
            return;
        }
        if items.iter().any(|p| !fsops::path_present(p) && fsops::split_archive_member(p).is_some()) {
            self.extract_archive_selection(items, dest, cx);
            return;
        }
        let names = fsops::find_conflicts(&items, &dest, cut);
        if names.is_empty() {
            self.start_transfer(items, dest, cut, Conflict::KeepBoth, cx);
        } else if !self.cfg.confirm_replace {
            // Keep the existing file and rename the incoming copy.
            self.start_transfer(items, dest, cut, Conflict::KeepBoth, cx);
        } else {
            let rows = fsops::plan_merge(&items, &dest);
            self.set_dialog(Dialog::MergeReview { items, dest, cut, rows });
            cx.notify();
        }
    }

    pub fn start_transfer(&mut self, items: Vec<PathBuf>, dest: PathBuf, cut: bool, policy: Conflict, cx: &mut Context<Self>) {
        self.start_transfer_journal(items, dest, cut, policy, None, cx);
    }

    fn start_transfer_journal(
        &mut self,
        items: Vec<PathBuf>,
        dest: PathBuf,
        cut: bool,
        policy: Conflict,
        existing: Option<crate::journal::Journal>,
        cx: &mut Context<Self>,
    ) {
        self.dialog = None;
        if let Some((need, free)) = fsops::copy_space_shortfall(&items, &dest, cut) {
            self.say(format!(
                "Not enough space: need {}, {} free",
                fsops::format_size(need),
                fsops::format_size(free)
            ));
            self.finish_pending_folder(false);
            cx.notify();
            return;
        }
        let n = items.len();
        let dest_name = dest.file_name().map(|d| d.to_string_lossy().into_owned()).unwrap_or_else(|| "/".into());
        let label = format!("{} {n} item{} to {dest_name}", if cut { "Moving" } else { "Copying" }, plural(n));
        let prog = Arc::new(OpProgress::default());
        prog.verify.store(self.cfg.verify_copy, std::sync::atomic::Ordering::Relaxed);
        let journal = match existing {
            Some(journal) => Ok(journal),
            None => crate::journal::Journal::start(&items, &dest, cut, policy, self.cfg.verify_copy),
        };
        match journal {
            Ok(journal) => {
                if let Ok(mut slot) = prog.journal.lock() {
                    *slot = Some(journal);
                }
            }
            Err(e) => {
                self.say(e);
                self.finish_pending_folder(false);
                cx.notify();
                return;
            }
        }
        let id = self.begin_op(&label, Some(prog.clone()), cx);
        let dest2 = dest.clone();
        let cut_items = items.clone();
        self.spawn_bg(
            move || {
                let mut result = fsops::transfer_with(&items, &dest, cut, policy, &prog);
                if result.error.is_none() && !result.cancelled {
                    if let Ok(mut slot) = prog.journal.lock() {
                        if let Some(journal) = slot.as_mut() {
                            if let Err(e) = journal.finish() {
                                result.error = Some(e);
                            }
                        }
                    }
                }
                result
            },
            move |this, t, cx| {
                let created: Vec<PathBuf> = t.pairs.iter().map(|(_, d)| d.clone()).collect();
                if let Some(folder) = this.pending_new_folder.take() {
                    let moved = if t.moved.is_empty() { t.pairs.clone() } else { t.moved.clone() };
                    this.push_undo(fsops::folder_with_selection_undo(folder, moved));
                } else if !t.pairs.is_empty() {
                    this.push_undo(if cut {
                        let moved = if t.moved.is_empty() { t.pairs.clone() } else { t.moved.clone() };
                        if t.displaced.is_empty() {
                            Undo::Moved(moved)
                        } else {
                            Undo::MovedOver { pairs: moved, displaced: t.displaced.clone() }
                        }
                    } else if t.displaced.is_empty() {
                        Undo::Copied(t.created.clone())
                    } else {
                        Undo::CopiedOver { created: t.created.clone(), displaced: t.displaced.clone() }
                    });
                }
                // Keep a cut on the clipboard until the move actually finishes. A conflict
                // dialog or a failed start used to drop it, so Cancel left nothing to paste.
                if cut && t.error.is_none() && !t.cancelled {
                    if this.clipboard.as_ref().is_some_and(|(paths, was_cut)| *was_cut && *paths == cut_items) {
                        this.clipboard = None;
                    }
                }
                let verb = if cut { "Moved" } else { "Copied" };
                let state = match (&t.error, t.cancelled) {
                    (Some(e), _) => OpState::Failed(e.clone()),
                    (None, true) => OpState::Cancelled,
                    _ => OpState::Done,
                };
                this.say(match (&t.error, t.cancelled) {
                    (Some(e), _) => format!("{verb} {} item{} before an error: {e}", created.len(), plural(created.len())),
                    (None, true) => format!("Cancelled after {} item{}", created.len(), plural(created.len())),
                    _ => format!("{verb} {} item{}", created.len(), plural(created.len())),
                });
                this.end_op(id, state);
                this.reload_all();
                if this.pane().path == dest2 {
                    this.pane_mut().select_paths(&created);
                }
                this.changed(cx);
            },
            cx,
        );
    }

    pub fn to_other_pane(&mut self, cut: bool, cx: &mut Context<Self>) {
        let t = self.tab();
        if t.panes.len() < 2 {
            self.say("Turn on dual pane first (F3)");
            cx.notify();
            return;
        }
        let dest = t.panes[1 - t.active_pane].path.clone();
        let items = self.pane().selected_paths();
        if !items.is_empty() {
            self.transfer_to(items, dest, cut, cx);
        }
    }

    // ----- delete / trash / undo ---------------------------------------------------------------

    pub fn trash_selected(&mut self, cx: &mut Context<Self>) {
        if self.pane().in_archive() {
            self.say("Archives are read-only here. Extract first to change them.");
            return;
        }
        let paths = self.pane().selected_paths();
        if paths.is_empty() {
            return;
        }
        if self.pane().in_trash() {
            self.set_dialog(Dialog::ConfirmDelete(paths));
            cx.notify();
            return;
        }
        if self.cfg.confirm_trash {
            self.set_dialog(Dialog::ConfirmTrash(paths));
            cx.notify();
            return;
        }
        self.trash_paths(paths, cx);
    }

    pub fn trash_paths(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        self.dialog = None;
        self.run_task(
            "Moving to Trash…",
            move || {
                let mut done = Vec::new();
                for p in &paths {
                    if let Err(e) = trash::delete(p) {
                        return (done, Some(e.to_string()));
                    }
                    done.push(p.clone());
                }
                (done, None)
            },
            |this, (done, err), cx| {
                if !done.is_empty() {
                    this.push_undo(Undo::Trashed(done.clone()));
                }
                this.say(match err {
                    Some(e) => format!("Couldn't move to Trash: {e}"),
                    None => format!("Moved {} item{} to Trash", done.len(), plural(done.len())),
                });
                this.reload_all();
                this.pane_mut().clear_selection();
                this.changed(cx);
            },
            cx,
        );
    }

    pub fn ask_delete_permanent(&mut self, cx: &mut Context<Self>) {
        let paths = self.pane().selected_paths();
        if paths.is_empty() {
            return;
        }
        if !self.cfg.menu_delete {
            self.say("Turn on Delete permanently in Settings to use this");
            cx.notify();
            return;
        }
        if self.cfg.confirm_delete {
            self.set_dialog(Dialog::ConfirmDelete(paths));
            cx.notify();
        } else {
            self.delete_permanent(paths, cx);
        }
    }

    pub fn delete_permanent(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        self.dialog = None;
        self.run_task(
            "Deleting…",
            move || -> Result<usize, String> {
                fsops::delete_permanently(&paths)?;
                Ok(paths.len())
            },
            |this, res, cx| {
                this.say(match res {
                    Ok(n) => format!("Permanently deleted {n} item{}", plural(n)),
                    Err(e) => format!("Couldn't delete: {e}"),
                });
                this.reload_all();
                this.pane_mut().clear_selection();
                this.changed(cx);
            },
            cx,
        );
    }

    fn selected_trash_ids(&self) -> Vec<PathBuf> {
        self.pane()
            .selected_entries()
            .iter()
            .filter_map(|entry| entry.trash_id.clone())
            .collect()
    }

    pub fn restore_to(&mut self, cx: &mut Context<Self>) {
        let ids = self.selected_trash_ids();
        if ids.is_empty() {
            self.say("Nothing to restore");
            return;
        }
        let dest = fsops::home_dir();
        self.set_dialog(Dialog::RestoreTo { ids, folders: fsops::list_subfolders(&dest), dest });
        cx.notify();
    }

    pub fn confirm_restore_to(&mut self, cx: &mut Context<Self>) {
        let Some(Dialog::RestoreTo { ids, dest, .. }) = self.dialog.as_ref() else { return };
        let (ids, dest) = (ids.clone(), dest.clone());
        self.dialog = None;
        self.run_task(
            "Restoring…",
            move || {
                let restored = fsops::restore_trash_ids(&ids)?;
                for path in &restored {
                    let Some(name) = path.file_name() else { continue };
                    let target = dest.join(name);
                    if path != &target && fsops::path_present(path) {
                        fs::rename(path, &target).map_err(|e| format!("Couldn't move restored file: {e}"))?;
                    }
                }
                Ok::<(), String>(())
            },
            |this, res, cx| {
                this.say(match res {
                    Ok(()) => "Restored".into(),
                    Err(e) => format!("Couldn't restore: {e}"),
                });
                this.reload_all();
                this.changed(cx);
            },
            cx,
        );
    }

    pub fn resume_journal(&mut self, cx: &mut Context<Self>) {
        let Some(Dialog::JournalRecover { path, .. }) = self.dialog.as_ref() else { return };
        let Some(journal) = crate::journal::Journal::load(path) else {
            self.dialog = None;
            return;
        };
        let left = journal.remaining();
        self.dialog = None;
        let mut journal = journal;
        if let Err(e) = journal.claim() {
            self.say(e);
            cx.notify();
            return;
        }
        if left.is_empty() {
            if let Err(e) = journal.finish() {
                self.say(e);
            }
            crate::journal::discard(&journal.path);
            cx.notify();
            return;
        }
        self.start_transfer_journal(left, journal.dest.clone(), journal.cut, journal.policy, Some(journal), cx);
    }

    pub fn rollback_journal(&mut self, cx: &mut Context<Self>) {
        let Some(Dialog::JournalRecover { path, .. }) = self.dialog.as_ref() else { return };
        let path = path.clone();
        self.dialog = None;
        self.run_task(
            "Rolling back…",
            move || crate::journal::Journal::load(&path).map(|journal| journal.rollback()).unwrap_or(Ok(())),
            |this, res, cx| {
                this.say(match res {
                    Ok(()) => "Rolled the transfer back".into(),
                    Err(e) => format!("Couldn't roll back: {e}"),
                });
                this.reload_all();
                this.changed(cx);
            },
            cx,
        );
    }

    fn check_archive_edits(&mut self, cx: &mut Context<Self>) {
        if self.dialog.is_some() {
            return;
        }
        for (archive, member, cache, seen) in &self.archive_opens {
            let Ok(modified) = fs::metadata(cache).and_then(|meta| meta.modified()) else { continue };
            if modified > *seen {
                self.set_dialog(Dialog::UpdateArchive {
                    archive: archive.clone(),
                    member: member.clone(),
                    cache: cache.clone(),
                });
                cx.notify();
                return;
            }
        }
    }

    pub fn update_archive(&mut self, cx: &mut Context<Self>) {
        let Some(Dialog::UpdateArchive { archive, member, cache }) = self.dialog.as_ref() else { return };
        let (archive, member, cache) = (archive.clone(), member.clone(), cache.clone());
        self.dialog = None;
        if let Some(open) = self.archive_opens.iter_mut().find(|open| open.2 == cache) {
            if let Ok(modified) = fs::metadata(&cache).and_then(|meta| meta.modified()) {
                open.3 = modified;
            }
        }
        self.run_task(
            "Updating archive…",
            move || fsops::replace_archive_member(&archive, &member, &cache),
            |this, res, cx| {
                this.say(match res {
                    Ok(()) => "Updated the archive".into(),
                    Err(e) => format!("Couldn't update the archive: {e}"),
                });
                this.changed(cx);
            },
            cx,
        );
    }

    pub fn restore_selected(&mut self, cx: &mut Context<Self>) {
        let ids = self.selected_trash_ids();
        self.run_task(
            "Restoring…",
            move || {
                if ids.is_empty() {
                    return Err("Nothing to restore".into());
                }
                fsops::restore_trash_ids(&ids).map(|_| ())
            },
            |this, res, cx| {
                this.say(match res {
                    Ok(()) => "Restored".to_string(),
                    Err(e) => format!("Couldn't restore: {e}"),
                });
                this.reload_all();
                this.changed(cx);
            },
            cx,
        );
    }

    pub fn empty_trash(&mut self, cx: &mut Context<Self>) {
        self.run_task(
            "Emptying Trash…",
            fsops::empty_trash,
            |this, res, cx| {
                this.say(match res {
                    Ok(()) => "Trash emptied".to_string(),
                    Err(e) => format!("Couldn't empty Trash: {e}"),
                });
                this.reload_all();
                this.changed(cx);
            },
            cx,
        );
    }

    pub fn undo(&mut self, cx: &mut Context<Self>) {
        let Some(u) = self.undo.pop() else {
            self.say("Nothing to undo");
            cx.notify();
            return;
        };
        self.run_task(
            "Undoing…",
            move || {
                let result = fsops::perform_undo(u.clone());
                (u, result)
            },
            |this, (u, res), cx| {
                match res {
                    Ok((updated, msg)) => {
                        this.redo.push(updated);
                        this.say(msg);
                    }
                    Err(e) => {
                        this.undo.push(u);
                        this.say(format!("Couldn't undo: {e}"));
                    }
                }
                this.reload_all();
                this.changed(cx);
            },
            cx,
        );
    }

    pub fn redo(&mut self, cx: &mut Context<Self>) {
        let Some(u) = self.redo.pop() else {
            self.say("Nothing to redo");
            cx.notify();
            return;
        };
        self.run_task(
            "Redoing…",
            move || {
                let result = fsops::perform_redo(u.clone());
                (u, result)
            },
            |this, (u, res), cx| {
                match res {
                    Ok((updated, msg)) => {
                        this.undo.push(updated);
                        this.say(msg);
                    }
                    Err(e) => {
                        this.redo.push(u);
                        this.say(format!("Couldn't redo: {e}"));
                    }
                }
                this.reload_all();
                this.changed(cx);
            },
            cx,
        );
    }

    // ----- create / rename ---------------------------------------------------------------------

    pub fn new_item(&mut self, kind: NewKind, cx: &mut Context<Self>) {
        if self.pane().in_trash() || self.pane().search.is_some() {
            return;
        }
        if fsops::is_home_page(&self.pane().path) {
            self.say("Open a folder to create items");
            cx.notify();
            return;
        }
        if self.pane().in_archive() {
            self.say("Archives are read-only here. Extract first to change them.");
            return;
        }
        let dir = self.pane().path.clone();
        let (name, folder) = match kind {
            NewKind::Folder => ("New folder", true),
            NewKind::File => ("New file", false),
            NewKind::Text => ("New text file.txt", false),
        };
        let path = fsops::unique_dest(&dir, name, folder);
        let res = if folder { fs::create_dir(&path) } else { fs::File::create(&path).map(|_| ()) };
        match res {
            Ok(()) => {
                self.push_undo(Undo::Created(path.clone()));
                self.reload_all();
                self.pane_mut().select_paths(std::slice::from_ref(&path));
                self.begin_rename(cx);
            }
            Err(e) => {
                self.say(format!("Couldn't create: {e}"));
                cx.notify();
            }
        }
    }

    pub fn new_folder_with_selection(&mut self, cx: &mut Context<Self>) {
        if self.pane().in_trash() || self.pane().search.is_some() || fsops::is_home_page(&self.pane().path) {
            return;
        }
        if self.pane().in_archive() {
            self.say("Archives are read-only here. Extract first to change them.");
            return;
        }
        let items = self.pane().selected_paths();
        if items.is_empty() {
            return;
        }
        let dir = self.pane().path.clone();
        let path = fsops::unique_dest(&dir, "New folder", true);
        if let Err(e) = fs::create_dir(&path) {
            self.say(format!("Couldn't create: {e}"));
            cx.notify();
            return;
        }
        self.pending_new_folder = Some(path.clone());
        self.transfer_to(items, path, true, cx);
    }

    pub fn create_links_selected(&mut self, cx: &mut Context<Self>) {
        if self.pane().in_trash() || self.pane().in_archive() || fsops::is_home_page(&self.pane().path) {
            self.say("Open a folder to create a link");
            cx.notify();
            return;
        }
        let dir = self.pane().path.clone();
        let items = self.pane().selected_paths();
        if items.is_empty() {
            return;
        }
        let mut created = Vec::new();
        for src in &items {
            match fsops::link_here(src, &dir) {
                Ok(link) => created.push(link),
                Err(e) => {
                    self.say(format!("Couldn't create a link: {e}"));
                    break;
                }
            }
        }
        if !created.is_empty() {
            self.push_undo(fsops::created_links_undo(created.clone()));
            self.reload_all();
            self.pane_mut().select_paths(&created);
            self.say(format!("Created {} link{}", created.len(), plural(created.len())));
        }
        self.changed(cx);
    }

    pub fn transfer_selected_to(&mut self, dest: PathBuf, cut: bool, cx: &mut Context<Self>) {
        let items = self.pane().selected_paths();
        if items.is_empty() {
            return;
        }
        if items.iter().any(|p| p == &dest) {
            self.say("Choose a different folder");
            cx.notify();
            return;
        }
        self.transfer_to(items, dest, cut, cx);
    }

    pub fn pick_transfer_folder(&mut self, cut: bool, cx: &mut Context<Self>) {
        let items = self.pane().selected_paths();
        if items.is_empty() {
            return;
        }
        let dest = if fsops::is_home_page(&self.pane().path) { fsops::home_dir() } else { self.pane().path.clone() };
        self.set_dialog(Dialog::PickFolder {
            title: if cut { "Move to".into() } else { "Copy to".into() },
            folders: fsops::list_subfolders(&dest),
            dest,
            items,
            cut,
            extract: false,
        });
        cx.notify();
    }

    pub fn begin_rename(&mut self, cx: &mut Context<Self>) {
        if self.pane().in_trash() {
            return;
        }
        if self.pane().in_archive() {
            self.say("Archives are read-only here. Extract first to change them.");
            return;
        }
        if self.pane().selected_paths().len() > 1 {
            self.open_bulk_rename(cx);
            return;
        }
        let p = self.pane();
        let path = match p.selected_paths().as_slice() {
            [one] => one.clone(),
            _ => match &p.cursor {
                Some(c) => c.clone(),
                None => return,
            },
        };
        let Some(ix) = p.index_of(&path) else { return };
        let Some(e) = p.entries.get(ix) else { return };
        let name = e.name.to_string();
        let stem_len = if e.is_dir {
            name.chars().count()
        } else {
            match name.rfind('.') {
                Some(dot) if dot > 0 => name[..dot].chars().count(),
                _ => name.chars().count(),
            }
        };
        let path = e.path.clone();
        self.pane_mut().select_only(ix);
        self.edit_buf = TextBuf::with_selection(name, 0, stem_len);
        self.edit = Some(Edit::Rename { path });
        self.changed(cx);
    }

    /// Leaves search/location/rename fields so clicks in the listing restore keyboard control.
    pub fn leave_fields(&mut self, cx: &mut Context<Self>) {
        match self.edit.clone() {
            Some(Edit::Rename { .. }) => self.commit_edit(cx),
            Some(Edit::Address) => {
                let text = self.edit_buf.text.trim().to_string();
                self.edit = None;
                self.palette_cmds.clear();
                if !text.is_empty() && !text.starts_with('/') && !text.starts_with('~') && !text.starts_with('>') && !text.contains("://") {
                    let q = text.strip_prefix('?').unwrap_or(&text).to_string();
                    if self.search_everywhere {
                        self.start_search(SearchKind::Name(q), format!("Results for \"{text}\""), cx);
                    } else {
                        let o = self.opts();
                        let p = self.pane_mut();
                        p.filter = q;
                        if p.search.is_none() {
                            p.rebuild(&o);
                        }
                    }
                }
                cx.notify();
            }
            Some(Edit::Palette) => self.cancel_edit(cx),
            Some(Edit::BulkPattern) | Some(Edit::TagName) | Some(Edit::SelectPattern) | Some(Edit::SettingsSearch) | None => {}
        }
    }

    pub fn start_edit(&mut self, edit: Edit, text: String, cx: &mut Context<Self>) {
        self.edit_buf = TextBuf::new(text);
        self.edit_buf.select_all();
        self.edit = Some(edit);
        cx.notify();
    }

    pub fn cancel_edit(&mut self, cx: &mut Context<Self>) {
        self.edit = None;
        self.palette_cmds.clear();
        cx.notify();
    }

    pub fn commit_edit(&mut self, cx: &mut Context<Self>) {
        let Some(edit) = self.edit.take() else { return };
        let raw = self.edit_buf.text.clone();
        let text = raw.trim().to_string();
        match edit {
            Edit::Rename { path, .. } => {
                let Some(parent) = path.parent().map(|p| p.to_path_buf()) else { return };
                let old = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                // Clicking away must not rename "report " to "report". Only trim when the
                // user actually changed the name.
                if raw == old || text.is_empty() || text == old {
                    cx.notify();
                    return;
                }
                if text.contains('/') {
                    self.say("A name can't contain \"/\"");
                    cx.notify();
                    return;
                }
                let to = parent.join(&text);
                if fsops::path_present(&to) {
                    self.say(format!("\"{text}\" already exists"));
                    cx.notify();
                    return;
                }
                match fs::rename(&path, &to) {
                    Ok(()) => {
                        self.push_undo(Undo::Rename { from: path, to: to.clone() });
                        self.say(format!("Renamed to \"{text}\""));
                        self.reload_all();
                        self.pane_mut().select_paths(&[to]);
                    }
                    Err(e) => self.say(format!("Couldn't rename: {e}")),
                }
                self.changed(cx);
            }
            Edit::Address => self.commit_omnibar(&text, cx),
            Edit::Palette => self.run_palette_selected(cx),
            Edit::BulkPattern => {
                if let Some(Dialog::BulkRename { pattern, .. }) = &mut self.dialog {
                    *pattern = text;
                }
                self.apply_bulk_rename(cx);
            }
            Edit::TagName => self.add_custom_tag(&text, cx),
            Edit::SelectPattern => {
                if let Some(Dialog::SelectPattern { pattern }) = &mut self.dialog {
                    *pattern = text;
                }
                self.apply_select_pattern(cx);
            }
            Edit::SettingsSearch => {
                self.settings_query = text;
                cx.notify();
            }
        }
    }

    pub fn open_bulk_rename(&mut self, cx: &mut Context<Self>) {
        let paths = self.pane().selected_paths();
        if paths.len() < 2 {
            return;
        }
        self.set_dialog(Dialog::BulkRename { paths, pattern: "{name}".into() });
        self.start_edit(Edit::BulkPattern, "{name}".into(), cx);
    }

    pub fn apply_bulk_rename(&mut self, cx: &mut Context<Self>) {
        let Some(Dialog::BulkRename { paths, pattern }) = self.dialog.as_ref() else { return };
        let (paths, pattern) = (paths.clone(), pattern.clone());
        self.dialog = None;
        self.edit = None;
        match fsops::bulk_rename(&paths, &pattern) {
            Ok(pairs) => {
                let new_paths: Vec<PathBuf> = pairs.iter().map(|(_, t)| t.clone()).collect();
                if !pairs.is_empty() {
                    self.push_undo(Undo::Renames(pairs));
                }
                self.reload_all();
                self.pane_mut().select_paths(&new_paths);
                self.say("Renamed items");
            }
            Err(e) => self.say(e),
        }
        self.changed(cx);
    }

    pub fn start_content_search(&mut self, cx: &mut Context<Self>) {
        let f = self.pane().filter.clone();
        let text = if f.starts_with('?') { f } else { format!("?{f}") };
        self.start_edit(Edit::Address, text, cx);
    }

    fn commit_omnibar(&mut self, text: &str, cx: &mut Context<Self>) {
        let t = text.trim();
        if t.is_empty() {
            self.exit_search(cx);
            return;
        }
        if let Some(cmd) = t.strip_prefix('>') {
            self.palette_cmds = crate::extras::palette_commands(&self.cfg);
            self.edit_buf = TextBuf::new(cmd.trim().to_string());
            self.palette_sel = 0;
            self.run_palette_selected(cx);
            return;
        }
        if let Some(q) = t.strip_prefix('?') {
            let q = q.trim();
            if q.is_empty() {
                return;
            }
            self.start_search(SearchKind::Content(q.to_string()), format!("Files containing \"{q}\""), cx);
            return;
        }
        if fsops::is_remote_uri(t) {
            self.connect_remote(t.to_string(), cx);
            return;
        }
        let path = if t == "~" {
            fsops::home_dir()
        } else if let Some(rest) = t.strip_prefix("~/") {
            fsops::home_dir().join(rest)
        } else {
            PathBuf::from(t)
        };
        if path.is_dir() || (path.is_file() && fsops::is_archive(&path)) || path.is_file() {
            self.navigate_str(t, cx);
        } else {
            self.start_search(SearchKind::Name(t.to_string()), format!("Results for \"{t}\""), cx);
        }
    }

    pub fn connect_remote(&mut self, uri: String, cx: &mut Context<Self>) {
        self.say(format!("Connecting to {uri}…"));
        cx.notify();
        self.run_task(
            "Connecting…",
            move || fsops::mount_remote(&uri),
            |this, res, cx| {
                match res {
                    Ok(path) => {
                        this.drives = fsops::drives();
                        this.dev_sig = fsops::device_signature();
                        this.navigate(path, cx);
                    }
                    Err(e) => this.say(e),
                }
                cx.notify();
            },
            cx,
        );
    }

    pub fn open_network_place(&mut self, uri: String, cx: &mut Context<Self>) {
        self.connect_remote(uri, cx);
    }

    pub fn remember_network_place(&mut self, uri: String) {
        if fsops::is_remote_uri(&uri) && !self.cfg.network_places.iter().any(|u| u == &uri) {
            self.cfg.network_places.push(uri);
            self.cfg.save();
        }
    }

    pub fn forget_network_place(&mut self, uri: &str, cx: &mut Context<Self>) {
        self.cfg.network_places.retain(|u| u != uri);
        self.cfg.save();
        cx.notify();
    }

    fn remember_session(&mut self) {
        self.cfg.session_active = self.active;
        self.cfg.session = self
            .tabs
            .iter()
            .map(|tab| SessionTab {
                active_pane: tab.active_pane,
                panes: tab.panes.iter().map(|p| p.path.clone()).collect(),
            })
            .collect();
    }

    pub fn type_ahead_active(&self) -> bool {
        !self.ta_buf.is_empty() && self.ta_time.is_some_and(|t| t.elapsed() <= Duration::from_millis(1000))
    }

    pub fn capture_shortcut(&mut self, id: String, cx: &mut Context<Self>) {
        self.shortcut_edit = Some(id);
        cx.notify();
    }

    pub fn on_key(&mut self, ev: &KeyDownEvent, window: &mut gpui::Window, cx: &mut Context<Self>) {
        if let Some(id) = self.shortcut_edit.clone() {
            let ks = &ev.keystroke;
            if ks.key == "escape" {
                self.shortcut_edit = None;
                cx.notify();
                return;
            }
            if let Some(binding) = crate::shortcuts::binding_from_key(ks.modifiers.control, ks.modifiers.alt, ks.modifiers.shift, &ks.key) {
                if let Some(other) = crate::shortcuts::conflict_for(&self.cfg.shortcuts, &id, &binding) {
                    self.say(format!("Already used by {other}"));
                    cx.notify();
                    return;
                }
                self.cfg.shortcuts.insert(id, binding);
                self.cfg.save();
                self.shortcut_edit = None;
                crate::bind_app_keys(&mut *cx, &self.cfg);
                cx.notify();
            }
            return;
        }
        let Some(edit) = self.edit.clone() else {
            let ks = &ev.keystroke;
            if self.dialog.is_some() {
                match ks.key.as_str() {
                    "enter" => self.activate_dialog_button(window, cx),
                    "escape" => {
                        self.dialog = None;
                        self.edit = None;
                        cx.notify();
                    }
                    "tab" => self.dialog_tab(ks.modifiers.shift, cx),
                    _ => {}
                }
                return;
            }
            if self.menu.is_some() {
                // Arrow keys, Enter and Esc are handled by the menu key bindings.
                return;
            }
            // Dolphin-style keyboard search: typing jumps to the first matching name.
            if self.menu.is_none() && !ks.modifiers.control && !ks.modifiers.alt && !ks.modifiers.platform {
                if self.type_ahead_active() && ks.key == "backspace" {
                    self.type_ahead_backspace(cx);
                    return;
                }
                if self.type_ahead_active() && (ks.key == "space" || ks.key_char.as_deref() == Some(" ")) {
                    self.type_ahead(" ", cx);
                    return;
                }
                if let Some(ch) = crate::extras::typed_printable(&ks.key, ks.key_char.as_deref(), ks.modifiers.shift) {
                    self.type_ahead(&ch, cx);
                }
            }
            return;
        };
        let ks = &ev.keystroke;
        let m = ks.modifiers;
        let palette_keys = matches!(edit, Edit::Palette)
            || (matches!(edit, Edit::Address) && self.edit_buf.text.trim_start().starts_with('>'));
        if palette_keys {
            if matches!(edit, Edit::Address) && self.palette_cmds.is_empty() {
                self.palette_cmds = crate::extras::palette_commands(&self.cfg);
            }
            match ks.key.as_str() {
                "up" => {
                    self.palette_sel = self.palette_sel.saturating_sub(1);
                    cx.notify();
                    return;
                }
                "down" => {
                    let n = self.palette_matches().len();
                    if n > 0 {
                        self.palette_sel = (self.palette_sel + 1).min(n - 1);
                    }
                    cx.notify();
                    return;
                }
                _ => {}
            }
        }
        match ks.key.as_str() {
            "tab" if self.dialog.is_some() => {
                self.dialog_tab(m.shift, cx);
                return;
            }
            "enter" if self.dialog.is_some() => return self.activate_dialog_button(window, cx),
            "enter" => return self.commit_edit(cx),
            "escape" => {
                if matches!(edit, Edit::Address) && (!self.pane().filter.is_empty() || self.pane().search.is_some()) {
                    self.edit = None;
                    self.exit_search(cx);
                } else if matches!(edit, Edit::SettingsSearch) {
                    self.settings_query.clear();
                    self.cancel_edit(cx);
                } else {
                    self.cancel_edit(cx);
                }
                return;
            }
            "backspace" => self.edit_buf.backspace(),
            "delete" => self.edit_buf.delete(),
            "left" if m.control || m.alt => self.edit_buf.word_left(m.shift),
            "right" if m.control || m.alt => self.edit_buf.word_right(m.shift),
            "left" => self.edit_buf.left(m.shift),
            "right" => self.edit_buf.right(m.shift),
            "home" => self.edit_buf.home(m.shift),
            "end" => self.edit_buf.end(m.shift),
            "a" if m.control => self.edit_buf.select_all(),
            "c" if m.control => {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(self.edit_buf.clipboard_text()));
            }
            "x" if m.control => {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(self.edit_buf.cut()));
            }
            "v" if m.control => {
                if let Some(text) = cx.read_from_clipboard().and_then(|c| c.text()) {
                    self.edit_buf.insert(text.lines().next().unwrap_or(""));
                }
            }
            _ => {
                if m.control || m.alt || m.platform {
                    return;
                }
                match &ks.key_char {
                    Some(ch) => self.edit_buf.insert(ch),
                    None => return,
                }
            }
        }
        if matches!(edit, Edit::SettingsSearch) {
            self.settings_query = self.edit_buf.text.clone();
        }
        if matches!(edit, Edit::Palette) || matches!(edit, Edit::Address) {
            self.palette_sel = 0;
            if matches!(edit, Edit::Address) && self.edit_buf.text.trim_start().starts_with('>') && self.palette_cmds.is_empty() {
                self.palette_cmds = crate::extras::palette_commands(&self.cfg);
            }
        }
        if matches!(edit, Edit::Address) {
            let q = self.edit_buf.text.clone();
            let path_like = q.starts_with('/') || q.starts_with('~') || q.starts_with('>') || q.contains("://");
            if !path_like {
                let filter = q.strip_prefix('?').unwrap_or(&q).to_string();
                if self.search_everywhere && !q.starts_with('?') {
                    self.queue_everywhere_search(filter, cx);
                } else {
                    let o = self.opts();
                    let p = self.pane_mut();
                    p.filter = filter;
                    if p.search.is_none() {
                        p.rebuild(&o);
                    }
                }
            }
        }
        cx.notify();
    }

    pub fn confirm_dialog(&mut self, cx: &mut Context<Self>) {
        match self.dialog.as_ref() {
            Some(Dialog::ConfirmDelete(paths)) => {
                let paths = paths.clone();
                self.delete_permanent(paths, cx);
            }
            Some(Dialog::ConfirmTrash(paths)) => {
                let paths = paths.clone();
                self.trash_paths(paths, cx);
            }
            Some(Dialog::MergeReview { items, dest, cut, .. }) => {
                let (items, dest, cut) = (items.clone(), dest.clone(), *cut);
                self.start_transfer(items, dest, cut, Conflict::KeepBoth, cx);
            }
            Some(Dialog::JournalRecover { .. }) => self.resume_journal(cx),
            Some(Dialog::UpdateArchive { .. }) => self.update_archive(cx),
            Some(Dialog::RestoreTo { .. }) => self.confirm_restore_to(cx),
            Some(Dialog::BulkRename { .. }) => self.apply_bulk_rename(cx),
            Some(Dialog::SelectPattern { .. }) => self.apply_select_pattern(cx),
            Some(Dialog::PickFolder { .. }) => self.pick_folder_confirm(cx),
            Some(Dialog::ConfirmClose) | Some(Dialog::ConfirmQuitTransfer) => {}
            Some(_) => {
                self.dialog = None;
                cx.notify();
            }
            None => {}
        }
    }

    pub fn dialog_tab(&mut self, backwards: bool, cx: &mut Context<Self>) {
        let n = self.dialog_btn_count.get();
        if n == 0 {
            return;
        }
        let cur = if self.dialog_btn == usize::MAX { n - 1 } else { self.dialog_btn.min(n - 1) };
        self.dialog_btn = if backwards { (cur + n - 1) % n } else { (cur + 1) % n };
        cx.notify();
    }

    pub fn activate_dialog_button(&mut self, window: &mut gpui::Window, cx: &mut Context<Self>) {
        let n = self.dialog_btn_count.get();
        let ix = if self.dialog_btn == usize::MAX {
            n.saturating_sub(1)
        } else {
            self.dialog_btn
        };
        let cancel = ix == 0
            && matches!(
                self.dialog.as_ref(),
                Some(
                    Dialog::ConfirmDelete(_)
                        | Dialog::ConfirmTrash(_)
                        | Dialog::BulkRename { .. }
                        | Dialog::SelectPattern { .. }
                        | Dialog::PickFolder { .. }
                        | Dialog::RestoreTo { .. }
                        | Dialog::UpdateArchive { .. }
                        | Dialog::JournalRecover { .. }
                        | Dialog::ConfirmClose
                        | Dialog::ConfirmQuitTransfer
                )
            );
        if cancel {
            self.dialog = None;
            self.edit = None;
            cx.notify();
            return;
        }
        if ix == 0 && matches!(self.dialog.as_ref(), Some(Dialog::MergeReview { .. })) {
            self.cancel_merge_review(cx);
            return;
        }
        match self.dialog.as_ref() {
            Some(Dialog::ConfirmDelete(paths)) => {
                let paths = paths.clone();
                self.delete_permanent(paths, cx);
            }
            Some(Dialog::ConfirmTrash(paths)) => {
                let paths = paths.clone();
                self.trash_paths(paths, cx);
            }
            Some(Dialog::ConfirmQuitTransfer) => {
                self.cancel_transfers();
                self.allow_close = true;
                self.dialog = None;
                self.flush_save();
                window.remove_window();
                cx.notify();
            }
            Some(Dialog::ConfirmClose) => {
                self.allow_close = true;
                self.dialog = None;
                self.flush_save();
                window.remove_window();
                cx.notify();
            }
            Some(_) => self.confirm_dialog(cx),
            None => {}
        }
    }

    pub fn on_escape(&mut self, cx: &mut Context<Self>) {
        if self.confirm_reset.is_some() {
            self.cancel_reset(cx);
            return;
        }
        if let Some(menu) = self.menu.as_mut() {
            if menu.open_sub.is_some() {
                menu.open_sub = None;
                menu.sub_focus = None;
                cx.notify();
                return;
            }
        }
        if self.menu.is_some() || self.dialog.is_some() {
            self.menu = None;
            self.dialog = None;
            self.edit = None;
            cx.notify();
        } else if self.pane().search.is_some() || !self.pane().filter.is_empty() || self.pane().type_filter != TypeFilter::All {
            self.exit_search(cx);
        } else {
            self.clear_selection(cx);
        }
    }

    // ----- search ------------------------------------------------------------------------------

    pub fn set_search_everywhere(&mut self, everywhere: bool, cx: &mut Context<Self>) {
        self.search_everywhere = everywhere;
        if matches!(self.edit, Some(Edit::Address)) {
            let q = self.edit_buf.text.trim().to_string();
            if !q.is_empty() && !q.starts_with('/') && !q.starts_with('~') && !q.starts_with('>') && !q.starts_with('?') && !q.contains("://") {
                if everywhere {
                    self.start_search(SearchKind::Name(q.clone()), format!("Results for \"{q}\""), cx);
                } else {
                    self.exit_search(cx);
                    self.start_edit(Edit::Address, q.clone(), cx);
                    let o = self.opts();
                    let p = self.pane_mut();
                    p.filter = q;
                    p.rebuild(&o);
                }
            }
        }
        cx.notify();
    }

    fn queue_everywhere_search(&mut self, query: String, cx: &mut Context<Self>) {
        self.search_gen = self.search_gen.wrapping_add(1);
        let token = self.search_gen;
        if query.trim().is_empty() {
            if self.pane().search.is_some() {
                self.exit_search(cx);
            }
            return;
        }
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(280)).await;
            this.update(cx, |this, cx| {
                if this.search_gen == token && this.search_everywhere {
                    this.start_search(SearchKind::Name(query.clone()), format!("Results for \"{query}\""), cx);
                }
            })
            .ok();
        })
        .detach();
    }

    pub fn start_search(&mut self, kind: SearchKind, label: String, cx: &mut Context<Self>) {
        if matches!(self.dialog.as_ref(), Some(Dialog::Settings)) {
            self.dialog = None;
        }
        if fsops::is_home_page(&self.pane().path) {
            self.navigate(fsops::home_dir(), cx);
        }
        if self.pane().in_archive() {
            self.search_archive(kind, label, cx);
            return;
        }
        let root = self.pane().path.clone();
        let (t, p) = (self.active, self.tab().active_pane);
        let o = self.opts();
        let pane = self.pane_mut();
        pane.search = Some(SearchInfo { label: label.into(), running: true, kind: kind.clone() });
        pane.entries.clear();
        pane.clear_selection();
        let root2 = root.clone();
        self.run_task(
            "Searching…",
            move || fsops::search(root, kind, o.show_hidden, o.show_tags, 5000),
            move |this, mut results, cx| {
                fsops::sort(&mut results, o.sort_key, o.sort_asc, o.folders_first, o.hidden_last);
                if let Some(pane) = this.tabs.get_mut(t).and_then(|t| t.panes.get_mut(p)) {
                    if pane.path == root2 && pane.search.is_some() {
                        let n = results.len();
                        pane.entries = results;
                        pane.rebuild_visual(o.group_by, pane.list_cols.max(1));
                        if let Some(s) = pane.search.as_mut() {
                            s.running = false;
                        }
                        this.say(format!("{n} result{}", plural(n)));
                    }
                }
                this.changed(cx);
            },
            cx,
        );
    }

    pub fn exit_search(&mut self, cx: &mut Context<Self>) {
        let o = self.opts();
        self.edit = None;
        let p = self.pane_mut();
        p.filter.clear();
        p.type_filter = TypeFilter::All;
        if p.search.take().is_some() {
            p.reload(&o);
        } else {
            p.rebuild(&o);
        }
        self.changed(cx);
    }

    // ----- tags, pins, misc --------------------------------------------------------------------

    pub fn toggle_tag(&mut self, tag: &str, cx: &mut Context<Self>) {
        if !self.cfg.tags {
            return;
        }
        if self.pane().in_archive() {
            self.say("Archives are read-only here. Extract first to change them.");
            return;
        }
        let entries = self.pane().selected_entries();
        if entries.is_empty() {
            return;
        }
        let has = |e: &fsops::Entry| e.tags.iter().any(|t| t.eq_ignore_ascii_case(tag));
        let all_have = entries.iter().all(|e| has(e));
        let targets: Vec<PathBuf> =
            entries.iter().filter(|e| all_have || !has(e)).map(|e| e.path.clone()).collect();
        let mut err = None;
        for p in &targets {
            if let Err(e) = fsops::toggle_tag(p, tag) {
                err = Some(e.to_string());
                break;
            }
        }
        self.say(match err {
            Some(e) => format!("Couldn't change tag (does this file system support extended attributes?): {e}"),
            None => format!("{} tag \"{tag}\"", if all_have { "Removed" } else { "Added" }),
        });
        self.reload_all();
        self.changed(cx);
    }

    pub fn all_tag_names(&self) -> Vec<String> {
        let mut names: Vec<String> = fsops::TAG_PRESETS.iter().map(|(n, _)| (*n).to_string()).collect();
        for tag in &self.cfg.custom_tags {
            if !names.iter().any(|n| n.eq_ignore_ascii_case(tag)) {
                names.push(tag.clone());
            }
        }
        names
    }

    pub fn open_tag_editor(&mut self, cx: &mut Context<Self>) {
        if !self.cfg.tags {
            self.say("Turn on tags in Configure kfiles first");
            cx.notify();
            return;
        }
        self.set_dialog(Dialog::Tags);
        self.start_edit(Edit::TagName, String::new(), cx);
    }

    pub fn add_custom_tag(&mut self, name: &str, cx: &mut Context<Self>) {
        let name = name.trim();
        if !fsops::valid_tag_name(name) {
            self.say("A tag name can't be empty or contain a comma");
            self.start_edit(Edit::TagName, name.to_string(), cx);
            return;
        }
        if self.cfg.custom_tags.iter().any(|t| t.eq_ignore_ascii_case(name))
            || fsops::TAG_PRESETS.iter().any(|(preset, _)| preset.eq_ignore_ascii_case(name))
        {
            self.say(format!("Tag \"{name}\" already exists"));
        } else {
            self.cfg.custom_tags.push(name.to_string());
            self.cfg.save();
        }
        self.set_dialog(Dialog::Tags);
        self.start_edit(Edit::TagName, String::new(), cx);
    }

    pub fn remove_custom_tag(&mut self, name: &str, cx: &mut Context<Self>) {
        self.cfg.custom_tags.retain(|t| !t.eq_ignore_ascii_case(name));
        self.cfg.save();
        cx.notify();
    }

    pub fn open_disk_usage(&mut self, cx: &mut Context<Self>) {
        if self.pane().in_archive() || fsops::is_home_page(&self.pane().path) || !self.pane().path.is_dir() {
            self.say("Open a folder to see what is using space");
            cx.notify();
            return;
        }
        let path = self.pane().path.clone();
        self.set_dialog(Dialog::DiskUsage { path: path.clone(), rows: None });
        cx.notify();
        cx.spawn(async move |this, cx| {
            let rows = cx.background_executor().spawn({
                let path = path.clone();
                async move { fsops::folder_usage(&path) }
            }).await;
            this.update(cx, |this, cx| {
                if let Some(Dialog::DiskUsage { path: open, rows: slot }) = &mut this.dialog {
                    if *open == path {
                        *slot = Some(rows);
                        cx.notify();
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    pub fn set_folder_icon(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.pane().selected_paths().into_iter().find(|p| p.is_dir()) else {
            self.say("Select a folder to set its icon");
            cx.notify();
            return;
        };
        if self.pane().in_archive() {
            self.say("Archives are read-only here. Extract first to change them.");
            cx.notify();
            return;
        }
        self.spawn_bg(
            fsops::choose_icon_file,
            move |this, icon, cx| {
                let Some(icon) = icon else {
                    if !fsops::has_tool("kdialog") && !fsops::has_tool("zenity") {
                        this.say("Install kdialog or zenity to choose an icon");
                    }
                    cx.notify();
                    return;
                };
                match fsops::set_folder_icon(&path, &icon) {
                    Ok(()) => {
                        this.say("Folder icon updated");
                        this.reload_all();
                    }
                    Err(e) => this.say(e),
                }
                this.changed(cx);
            },
            cx,
        );
    }

    pub fn clear_folder_icon(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.pane().selected_paths().into_iter().find(|p| p.is_dir()) else { return };
        match fsops::clear_folder_icon(&path) {
            Ok(()) => {
                self.reload_all();
                self.say("Folder icon reset");
            }
            Err(e) => self.say(e),
        }
        self.changed(cx);
    }

    fn add_into_archive(&mut self, items: Vec<PathBuf>, archive: PathBuf, inner: PathBuf, cx: &mut Context<Self>) {
        if items.iter().any(|p| p == &archive || fsops::split_archive_member(p).is_some()) {
            self.say("Extract files from an archive before adding them to another archive.");
            cx.notify();
            return;
        }
        let archive2 = archive.clone();
        self.run_task(
            "Adding to archive…",
            move || fsops::drop_into_archive(&archive, &inner, &items),
            move |this, result, cx| {
                match result {
                    Ok(()) => this.say(format!(
                        "Added to {}",
                        archive2.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "archive".into())
                    )),
                    Err(e) => this.say(e),
                }
                this.reload_all();
                this.changed(cx);
            },
            cx,
        );
    }

    pub fn pin(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.cfg.show_network {
            if let Some(uri) = fsops::remote_uri_for(&path) {
                self.remember_network_place(uri);
                cx.notify();
                return;
            }
        }
        if !self.cfg.pins.contains(&path) {
            self.cfg.pins.push(path);
            self.cfg.save();
        }
        cx.notify();
    }

    pub fn unpin(&mut self, path: &PathBuf, cx: &mut Context<Self>) {
        self.cfg.pins.retain(|p| p != path);
        self.cfg.save();
        cx.notify();
    }

    pub fn rotate_selected(&mut self, clockwise: bool, cx: &mut Context<Self>) {
        let Some(path) = self.pane().selected_entries().into_iter().find(|e| e.is_image).map(|e| e.path.clone()) else {
            self.say("Select an image to rotate");
            return;
        };
        self.run_task(
            "Rotating…",
            move || fsops::rotate_image(&path, clockwise).map(|_| path),
            |this, res, cx| {
                match res {
                    Ok(path) => {
                        this.thumb_seen.remove(&path);
                        this.thumb_retry.remove(&path);
                        this.say("Rotated image");
                        this.reload_all();
                        this.pane_mut().select_paths(&[path]);
                    }
                    Err(e) => this.say(e),
                }
                this.changed(cx);
            },
            cx,
        );
    }

    pub fn set_wallpaper_selected(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.pane().selected_entries().into_iter().find(|e| e.is_image).map(|e| e.path.clone()) else {
            self.say("Select an image to use as wallpaper");
            return;
        };
        self.run_task(
            "Setting wallpaper…",
            move || fsops::set_wallpaper(&path),
            |this, res, _cx| match res {
                Ok(()) => this.say("Wallpaper updated"),
                Err(e) => this.say(e),
            },
            cx,
        );
    }

    fn selected_file(&self) -> Option<PathBuf> {
        self.pane().selected_entries().into_iter().find(|e| !e.is_dir).map(|e| e.path.clone())
    }

    pub fn play_with(&mut self, bin: &'static str, cx: &mut Context<Self>) {
        let Some(path) = self.pane().selected_paths().into_iter().next() else { return };
        if let Err(e) = fsops::spawn_with_path(bin, &path) {
            self.say(e);
        }
        cx.notify();
    }

    pub fn extract_audio_selected(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.selected_file() else { return };
        self.run_task(
            "Extracting audio…",
            move || fsops::extract_audio(&path),
            |this, res, cx| {
                match res {
                    Ok(out) => {
                        this.say(format!("Created {}", out.file_name().unwrap_or_default().to_string_lossy()));
                        this.reload_all();
                        this.pane_mut().select_paths(&[out]);
                    }
                    Err(e) => this.say(e),
                }
                this.changed(cx);
            },
            cx,
        );
    }

    pub fn copy_hash(&mut self, kind: &'static str, cx: &mut Context<Self>) {
        let Some(path) = self.selected_file() else {
            self.say("Select a file to hash");
            return;
        };
        self.run_task(
            "Hashing…",
            move || fsops::hash_one(&path, kind),
            move |this, res, cx| {
                match res {
                    Ok(hash) => {
                        cx.write_to_clipboard(ClipboardItem::new_string(hash));
                        this.say(format!("Copied {kind}"));
                    }
                    Err(e) => this.say(e),
                }
                cx.notify();
            },
            cx,
        );
    }

    pub fn copy_name(&mut self, cx: &mut Context<Self>) {
        let names: Vec<String> = self.pane().selected_entries().iter().map(|e| e.name.to_string()).collect();
        if names.is_empty() {
            return;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(names.join("\n")));
        self.say("Copied file name");
        cx.notify();
    }

    pub fn open_in_editor(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.selected_file() else { return };
        let Some(bin) = fsops::editor_bin(Some(self.cfg.preferred_editor.as_str()).filter(|s| !s.is_empty())) else {
            self.say("No text editor found");
            return;
        };
        if let Err(e) = fsops::spawn_with_path(&bin, &path) {
            self.say(e);
        }
        cx.notify();
    }

    pub fn send_to_device(&mut self, cx: &mut Context<Self>) {
        let paths = self.pane().selected_paths();
        if paths.is_empty() {
            return;
        }
        if fsops::has_tool("kdeconnect-handler") {
            for p in &paths {
                if let Err(e) = fsops::spawn_with_path("kdeconnect-handler", p) {
                    self.say(e);
                    break;
                }
            }
        } else if fsops::has_tool("kdeconnect-cli") {
            self.say("Install kdeconnect-handler, or pair a phone in KDE Connect");
        } else {
            self.say("KDE Connect is not installed");
        }
        cx.notify();
    }

    pub fn show_hex_dump(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.selected_file() else { return };
        let title = format!("Hex dump · {}", path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
        let body = fsops::hex_dump(&path, 4096);
        self.set_dialog(Dialog::Info { title, rows: Vec::new(), body });
        cx.notify();
    }

    pub fn compare_selected(&mut self, cx: &mut Context<Self>) {
        let paths = self.pane().selected_paths();
        if paths.len() != 2 {
            self.say("Select two files to compare");
            return;
        }
        let Some(bin) = fsops::first_tool(&["meld", "kompare", "kdiff3"]) else {
            self.say("Install meld, kompare or kdiff3 to compare files");
            return;
        };
        let ok = crate::cmd::Command::new(bin).arg(&paths[0]).arg(&paths[1]).spawn().is_ok();
        if !ok {
            self.say(format!("Couldn't start {bin}"));
        }
        cx.notify();
    }

    pub fn open_terminal_here(&mut self, cx: &mut Context<Self>) {
        let dir = self
            .pane()
            .selected_entries()
            .into_iter()
            .find(|e| e.is_dir)
            .map(|e| e.path.clone())
            .unwrap_or_else(|| fsops::action_dir(&self.pane().path));
        let pref = self.cfg.preferred_terminal.clone();
        if !fsops::open_terminal_with(&dir, Some(pref.as_str()).filter(|s| !s.is_empty())) {
            self.say("No supported terminal found (tried konsole, gnome-terminal, kitty, alacritty, wezterm, foot, xterm)");
        }
        cx.notify();
    }

    pub fn open_terminal(&mut self, cx: &mut Context<Self>) {
        let dir = if self.pane().in_archive() {
            self.pane().path.parent().map(Path::to_path_buf).unwrap_or_else(|| self.pane().path.clone())
        } else {
            fsops::action_dir(&self.pane().path)
        };
        let pref = self.cfg.preferred_terminal.clone();
        if !fsops::open_terminal_with(&dir, Some(pref.as_str()).filter(|s| !s.is_empty())) {
            self.say("No supported terminal found (tried konsole, gnome-terminal, kitty, alacritty, wezterm, foot, xterm)");
        }
        cx.notify();
    }

    pub fn compress_selected_as(&mut self, kind: &'static str, cx: &mut Context<Self>) {
        let paths = self.pane().selected_paths();
        if paths.is_empty() {
            return;
        }
        self.run_task(
            "Compressing…",
            move || fsops::compress_as(&paths, kind),
            |this, res, cx| {
                match res {
                    Ok(out) => {
                            this.push_undo(Undo::Created(out.clone()));
                        this.say(format!("Created {}", out.file_name().unwrap_or_default().to_string_lossy()));
                        this.reload_all();
                        this.pane_mut().select_paths(&[out]);
                    }
                    Err(e) => this.say(e),
                }
                this.changed(cx);
            },
            cx,
        );
    }

    pub fn extract_selected(&mut self, cx: &mut Context<Self>) {
        self.extract_with(false, cx);
    }

    pub fn smart_extract(&mut self, cx: &mut Context<Self>) {
        self.extract_with(true, cx);
    }

    fn extract_with(&mut self, smart: bool, cx: &mut Context<Self>) {
        let archives: Vec<PathBuf> = self.pane().selected_paths().into_iter().filter(|p| fsops::is_archive(p)).collect();
        if archives.is_empty() {
            return;
        }
        self.run_task(
            "Extracting…",
            move || {
                let mut out = Vec::new();
                for path in &archives {
                    out.push(if smart { fsops::extract_smart(path) } else { fsops::extract(path) }?);
                }
                Ok::<_, String>(out)
            },
            |this, res, cx| {
                match res {
                    Ok(outs) => {
                        for out in &outs {
                            this.push_undo(Undo::Created(out.clone()));
                        }
                        this.say(if outs.len() == 1 {
                            format!("Extracted to {}", outs[0].file_name().unwrap_or_default().to_string_lossy())
                        } else {
                            format!("Extracted {} archives", outs.len())
                        });
                        this.reload_all();
                        this.pane_mut().select_paths(&outs);
                    }
                    Err(e) => this.say(e),
                }
                this.changed(cx);
            },
            cx,
        );
    }

    pub fn open_properties(&mut self, cx: &mut Context<Self>) {
        let mut paths = self.pane().selected_paths();
        if paths.is_empty() {
            let path = self.pane().path.clone();
            paths = vec![if fsops::is_home_page(&path) { PathBuf::from("/") } else { path }];
        }
        let props = fsops::props_for(&paths);
        let key = paths.clone();
        let hash_path = (paths.len() == 1 && paths[0].is_file()).then(|| paths[0].clone());
        self.set_dialog(Dialog::Properties {
            paths: paths.clone(),
            props,
            total: None,
            tab: 0,
            md5: None,
            sha1: None,
            sha256: None,
            sha512: None,
            hash_busy: Vec::new(),
            media: None,
            verify: String::new(),
            pick_app: false,
        });
        cx.notify();
        let key_size = key.clone();
        cx.spawn(async move |this, cx| {
            let total = cx.background_executor().spawn(async move { fsops::total_size(&paths) }).await;
            this.update(cx, |this, cx| {
                if let Some(Dialog::Properties { paths, total: t, .. }) = &mut this.dialog {
                    if *paths == key_size {
                        *t = Some(total);
                        cx.notify();
                    }
                }
            })
            .ok();
        })
        .detach();
        if let Some(path) = hash_path {
            self.calc_prop_hash("md5", cx);
            let media_path = path.clone();
            cx.spawn(async move |this, cx| {
                let path = media_path.clone();
                let details = cx.background_executor().spawn(async move { fsops::mediainfo_details(&media_path) }).await;
                this.update(cx, |this, cx| {
                    if let Some(Dialog::Properties { paths, media, .. }) = &mut this.dialog {
                        if paths.len() == 1 && paths[0] == path {
                            *media = Some(details);
                            cx.notify();
                        }
                    }
                })
                .ok();
            })
            .detach();
        }
    }

    pub fn drag_props_resize(&mut self, x: f32, y: f32, cx: &mut Context<Self>) {
        let Some((sx, sy, sw, sh)) = self.props_resize else { return };
        let max_w = (self.vw - 32.0).max(420.0);
        let max_h = (self.vh - 32.0).max(360.0);
        self.props_w = (sw + x - sx).clamp(420.0, max_w);
        self.props_h = (sh + y - sy).clamp(360.0, max_h);
        cx.notify();
    }

    pub fn finish_props_resize(&mut self) {
        self.props_resize = None;
        let w = self.props_w.round() as u32;
        let h = self.props_h.round() as u32;
        if self.cfg.props_w != w || self.cfg.props_h != h {
            self.cfg.props_w = w;
            self.cfg.props_h = h;
            self.cfg.save();
        }
    }

    pub fn begin_col_drag(&mut self, which: u8, x: f32) {
        let w = match which {
            1 => self.cfg.col_date,
            2 => crate::model::kind_column_width(self.cfg.col_kind, self.pane().in_trash()),
            _ => self.cfg.col_size,
        };
        self.col_drag = Some((which, x, w));
    }

    pub fn drag_col(&mut self, x: f32, cx: &mut Context<Self>) {
        let Some((which, sx, sw)) = self.col_drag else { return };
        let next = (sw as f32 + x - sx).round() as i32;
        match which {
            1 => self.cfg.col_date = next.clamp(90, 280) as u32,
            2 => self.cfg.col_kind = next.clamp(70, 240) as u32,
            _ => self.cfg.col_size = next.clamp(56, 240) as u32,
        }
        cx.notify();
    }

    pub fn finish_col_drag(&mut self) {
        if self.col_drag.take().is_some() {
            self.cfg.save();
        }
    }

    pub fn set_type_filter(&mut self, filter: TypeFilter, cx: &mut Context<Self>) {
        let o = self.opts();
        let p = self.pane_mut();
        p.type_filter = filter;
        if p.search.is_none() {
            p.rebuild(&o);
        }
        self.changed(cx);
    }

    pub fn open_select_pattern(&mut self, cx: &mut Context<Self>) {
        self.set_dialog(Dialog::SelectPattern { pattern: "*.".into() });
        self.start_edit(Edit::SelectPattern, "*.".into(), cx);
    }

    pub fn apply_select_pattern(&mut self, cx: &mut Context<Self>) {
        if matches!(self.edit, Some(Edit::SelectPattern)) {
            if let Some(Dialog::SelectPattern { pattern }) = &mut self.dialog {
                *pattern = self.edit_buf.text.trim().to_string();
            }
        }
        let pattern = match &self.dialog {
            Some(Dialog::SelectPattern { pattern }) => pattern.clone(),
            _ => self.edit_buf.text.trim().to_string(),
        };
        self.dialog = None;
        self.edit = None;
        if pattern.trim().is_empty() {
            cx.notify();
            return;
        }
        let paths: Vec<PathBuf> = self
            .pane()
            .entries
            .iter()
            .filter(|e| fsops::name_matches(&pattern, &e.name))
            .map(|e| e.path.clone())
            .collect();
        let n = paths.len();
        self.pane_mut().select_paths(&paths);
        self.say(format!("Selected {n} item{}", plural(n)));
        self.changed(cx);
    }

    pub fn open_entry_folder(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if let Some((archive, member)) = fsops::split_archive_member(&path) {
            let inner = member.parent().map(Path::to_path_buf).unwrap_or_default();
            self.navigate_loc(NavLoc { path: archive, inner: Some(inner) }, cx);
        } else {
            let Some(parent) = path.parent().map(Path::to_path_buf) else { return };
            self.navigate(parent, cx);
        }
        self.pane_mut().select_paths(&[path]);
        self.changed(cx);
    }

    pub fn reorder_pin(&mut self, from: PathBuf, onto: PathBuf, cx: &mut Context<Self>) {
        if from == onto {
            return;
        }
        let Some(from_ix) = self.cfg.pins.iter().position(|p| p == &from) else { return };
        let Some(mut onto_ix) = self.cfg.pins.iter().position(|p| p == &onto) else { return };
        let pin = self.cfg.pins.remove(from_ix);
        if from_ix < onto_ix {
            onto_ix -= 1;
        }
        self.cfg.pins.insert(onto_ix, pin);
        self.cfg.save();
        cx.notify();
    }

    pub fn calc_prop_hash(&mut self, kind: &'static str, cx: &mut Context<Self>) {
        let Some(Dialog::Properties { paths, hash_busy, md5, sha1, sha256, sha512, .. }) = &mut self.dialog else { return };
        if paths.len() != 1 || !paths[0].is_file() {
            return;
        }
        let already = match kind {
            "sha1" => sha1.is_some(),
            "sha256" => sha256.is_some(),
            "sha512" => sha512.is_some(),
            _ => md5.is_some(),
        };
        if already || hash_busy.iter().any(|k| k == kind) {
            return;
        }
        hash_busy.push(kind.to_string());
        let path = paths[0].clone();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx.background_executor().spawn({
                let path = path.clone();
                async move { fsops::hash_one(&path, kind) }
            }).await;
            this.update(cx, |this, cx| {
                if let Some(Dialog::Properties { paths, hash_busy, md5, sha1, sha256, sha512, .. }) = &mut this.dialog {
                    if paths.len() == 1 && paths[0] == path {
                        hash_busy.retain(|k| k != kind);
                        if let Ok(hash) = result {
                            match kind {
                                "sha1" => *sha1 = Some(hash),
                                "sha256" => *sha256 = Some(hash),
                                "sha512" => *sha512 = Some(hash),
                                _ => *md5 = Some(hash),
                            }
                        }
                        cx.notify();
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    pub fn set_prop_mode(&mut self, mode: u32, cx: &mut Context<Self>) {
        let Some(Dialog::Properties { paths, props, .. }) = &mut self.dialog else { return };
        if paths.len() != 1 {
            return;
        }
        let path = paths[0].clone();
        match fsops::set_mode(&path, mode) {
            Ok(()) => {
                *props = fsops::props_for(&[path]);
            }
            Err(e) => self.say(e),
        }
        cx.notify();
    }

    // ----- view state --------------------------------------------------------------------------

    pub fn set_sort(&mut self, key: SortKey, cx: &mut Context<Self>) {
        if self.cfg.sort_key == key {
            self.cfg.sort_asc = !self.cfg.sort_asc;
        } else {
            self.cfg.sort_key = key;
            self.cfg.sort_asc = true;
        }
        self.remember_view();
        let o = self.opts();
        for tab in &mut self.tabs {
            for pane in &mut tab.panes {
                pane.resort(&o);
            }
        }
        cx.notify();
    }

    pub fn set_view(&mut self, v: ViewMode, cx: &mut Context<Self>) {
        self.cfg.view = v;
        self.remember_view();
        cx.notify();
    }

    pub fn set_group(&mut self, g: GroupBy, cx: &mut Context<Self>) {
        self.cfg.group_by = g;
        self.remember_view();
        let o = self.opts();
        for tab in &mut self.tabs {
            for pane in &mut tab.panes {
                pane.resort(&o);
            }
        }
        cx.notify();
    }

    fn remember_view(&mut self) {
        let path = self.pane().path.clone();
        self.cfg.remember_folder_view(&path);
        self.cfg.save();
    }

    pub fn toggle_hidden(&mut self, cx: &mut Context<Self>) {
        self.cfg.show_hidden = !self.cfg.show_hidden;
        self.cfg.save();
        self.reset_thumb_jobs();
        self.reload_all();
        self.changed(cx);
    }

    pub fn toggle_preview(&mut self, cx: &mut Context<Self>) {
        self.cfg.preview = !self.cfg.preview;
        self.cfg.save();
        self.changed(cx);
    }

    pub fn toggle_dual(&mut self, cx: &mut Context<Self>) {
        let o = self.opts();
        let tab = self.tab_mut();
        if tab.panes.len() == 1 {
            let mut p = Pane::new(tab.panes[0].path.clone());
            p.reload(&o);
            tab.panes.push(p);
        } else {
            let keep = tab.panes.remove(tab.active_pane);
            tab.panes = vec![keep];
            tab.active_pane = 0;
        }
        self.changed(cx);
    }

    pub fn switch_pane(&mut self, cx: &mut Context<Self>) {
        let tab = self.tab_mut();
        if tab.panes.len() > 1 {
            tab.active_pane = 1 - tab.active_pane;
            self.changed(cx);
        }
    }

    // ----- tabs --------------------------------------------------------------------------------

    pub fn new_tab(&mut self, cx: &mut Context<Self>) {
        let o = self.opts();
        let mut t = Tab::new(fsops::home_page());
        t.panes[0].reload(&o);
        self.recent = fsops::recent_files(12);
        self.tabs.insert(self.active + 1, t);
        self.active += 1;
        self.changed(cx);
    }

    pub fn new_tab_at(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let o = self.opts();
        let mut t = Tab::new(path);
        t.panes[0].reload(&o);
        self.tabs.insert(self.active + 1, t);
        self.active += 1;
        self.changed(cx);
    }

    pub fn close_tab(&mut self, ix: usize, cx: &mut Context<Self>) {
        if self.tabs.len() <= 1 || ix >= self.tabs.len() {
            return;
        }
        let closed = self.tabs.remove(ix);
        self.closed_tabs.push(closed);
        if self.closed_tabs.len() > 20 {
            self.closed_tabs.remove(0);
        }
        if self.active > ix || self.active >= self.tabs.len() {
            self.active = self.active.saturating_sub(1);
        }
        self.changed(cx);
    }

    pub fn begin_tab_drag(&mut self, ix: usize) {
        self.tab_tear = Some((ix, false));
    }

    pub fn note_tab_drag(&mut self, ix: usize, outside: bool) {
        match self.tab_tear {
            Some((cur, flag)) if cur == ix => self.tab_tear = Some((ix, flag || outside)),
            _ => self.tab_tear = Some((ix, outside)),
        }
    }

    pub fn finish_tab_drag(&mut self, pos: gpui::Point<gpui::Pixels>, window: &mut gpui::Window, cx: &mut Context<Self>) {
        let Some((ix, outside)) = self.tab_tear.take() else { return };
        let size = window.viewport_size();
        let left = pos.x < gpui::px(0.) || pos.y < gpui::px(0.) || pos.x > size.width || pos.y > size.height;
        if outside || left {
            self.detach_tab_to_window(ix, window, cx);
        }
    }

    pub fn detach_tab_to_window(&mut self, ix: usize, window: &mut gpui::Window, cx: &mut Context<Self>) {
        if self.tabs.len() <= 1 || ix >= self.tabs.len() {
            return;
        }
        let tab = self.tabs.remove(ix);
        if self.active > ix || self.active >= self.tabs.len() {
            self.active = self.active.saturating_sub(1);
        }
        crate::open_files_window_tab(tab, window, self.cfg.window_background(), cx);
        self.changed(cx);
    }

    pub fn reopen_tab(&mut self, cx: &mut Context<Self>) {
        let Some(mut tab) = self.closed_tabs.pop() else { return };
        let o = self.opts();
        for pane in &mut tab.panes {
            pane.search = None;
            pane.reload(&o);
        }
        self.tabs.insert(self.active + 1, tab);
        self.active += 1;
        self.changed(cx);
    }

    pub fn band_start(&mut self, pane: usize, x: f32, y: f32, additive: bool, cx: &mut Context<Self>) {
        if pane >= self.tab().panes.len() {
            return;
        }
        self.leave_fields(cx);
        self.tab_mut().active_pane = pane;
        let base = if additive { self.tab().panes[pane].selected.clone() } else { Default::default() };
        if !additive {
            self.tab_mut().panes[pane].clear_selection();
        }
        self.band = Some(RubberBand {
            pane,
            x0: x,
            y0: y,
            x1: x,
            y1: y,
            additive,
            dragged: false,
            base,
        });
        cx.notify();
    }

    pub fn band_move(&mut self, x: f32, y: f32, cx: &mut Context<Self>) {
        let Some(mut band) = self.band.clone() else { return };
        band.x1 = x;
        band.y1 = y;
        if (band.x1 - band.x0).abs() > 3.0 || (band.y1 - band.y0).abs() > 3.0 {
            band.dragged = true;
        }
        if band.dragged {
            let hits = self.items_in_band(&band);
            if let Some(p) = self.tabs.get_mut(self.active).and_then(|t| t.panes.get_mut(band.pane)) {
                let mut sel = band.base.clone();
                for ix in hits {
                    if let Some(path) = p.path_at(ix) {
                        sel.insert(path);
                    }
                }
                p.selected = sel;
            }
        }
        self.band = Some(band);
        cx.notify();
    }

    pub fn band_end(&mut self, cx: &mut Context<Self>) {
        let Some(band) = self.band.take() else { return };
        if !band.dragged && !band.additive {
            if let Some(p) = self.tabs.get_mut(self.active).and_then(|t| t.panes.get_mut(band.pane)) {
                p.clear_selection();
            }
        }
        self.band_consumed = band.dragged;
        self.update_preview();
        self.enrich_preview(cx);
        cx.notify();
    }

    fn items_in_band(&self, band: &RubberBand) -> Vec<usize> {
        let Some(&(lx, ly, lw, lh)) = self.listing_bounds.get(band.pane) else { return Vec::new() };
        if lw <= 0.0 || lh <= 0.0 {
            return Vec::new();
        }
        let pane = &self.tab().panes[band.pane];
        let scroll = {
            let base = pane.scroll.0.borrow().base_handle.clone();
            (-f32::from(base.offset().y)).max(0.0)
        };
        let (x0, x1) = (band.x0.min(band.x1), band.x0.max(band.x1));
        let (y0, y1) = (band.y0.min(band.y1), band.y0.max(band.y1));
        let view = self.layout_for_pane(band.pane);
        let header = if view == ViewMode::Details { 30.0 } else { 0.0 };
        let tiled = matches!(view, ViewMode::Grid | ViewMode::List | ViewMode::Cards);
        let density = self.cfg.density;
        let (cell_w, row_h) = if view == ViewMode::List {
            list_dims(self.cfg.list_icon, density)
        } else if view == ViewMode::Cards {
            cards_dims(self.cfg.grid_icon, density)
        } else if view == ViewMode::Grid {
            grid_dims_for(self.cfg.grid_icon, density, self.cfg.grid_sizes)
        } else {
            (lw, list_dims(self.cfg.list_icon, density).1)
        };
        let inset = density.tile_inset();
        let gap = density.tile_gap();
        let top = if tiled { gap } else { 0.0 };
        let mut hits = Vec::new();
        let mut y = ly + header + top - scroll;
        for row in &pane.visual {
            match row {
                VisualRow::Header(_) => y += 26.0,
                VisualRow::Items(ixs) => {
                    if tiled {
                        for (col, ix) in ixs.iter().enumerate() {
                            let ix0 = lx + inset + col as f32 * (cell_w + gap);
                            let iy0 = y;
                            if ix0 < x1 && ix0 + cell_w > x0 && iy0 < y1 && iy0 + row_h > y0 {
                                hits.push(*ix);
                            }
                        }
                    } else {
                        for ix in ixs {
                            if lx < x1 && lx + lw > x0 && y < y1 && y + row_h > y0 {
                                hits.push(*ix);
                            }
                        }
                    }
                    y += row_h;
                }
            }
        }
        hits
    }

    pub fn switch_tab(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix < self.tabs.len() {
            self.leave_fields(cx);
            self.active = ix;
            self.changed(cx);
        }
    }

    fn search_archive(&mut self, kind: SearchKind, label: String, cx: &mut Context<Self>) {
        let archive = self.pane().path.clone();
                let query = match &kind {
            SearchKind::Name(q) | SearchKind::Content(q) | SearchKind::Tag(q) => q.to_lowercase(),
        };
        let (t, p) = (self.active, self.tab().active_pane);
        let o = self.opts();
        let pane = self.pane_mut();
        pane.search = Some(SearchInfo { label: label.into(), running: true, kind: kind.clone() });
        pane.entries.clear();
        pane.clear_selection();
        let archive2 = archive.clone();
        self.run_task(
            "Searching archive…",
            move || {
                let mut results = Vec::new();
                if let Ok(members) = fsops::list_archive_members(&archive) {
                    for m in members {
                        let name = m.rel.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
                        if name.contains(&query) {
                            results.push(fsops::list_archive(&archive, m.rel.parent().unwrap_or(Path::new("")), true)
                                .unwrap_or_default()
                                .into_iter()
                                .find(|e| e.path == archive.join(&m.rel)));
                        }
                    }
                }
                results.into_iter().flatten().collect::<Vec<_>>()
            },
            move |this, mut results, cx| {
                fsops::sort(&mut results, o.sort_key, o.sort_asc, o.folders_first, o.hidden_last);
                if let Some(pane) = this.tabs.get_mut(t).and_then(|t| t.panes.get_mut(p)) {
                    if pane.path == archive2 && pane.search.is_some() {
                        let n = results.len();
                        for e in &mut results {
                            e.subtitle = e.path.parent().map(|p| p.display().to_string()).unwrap_or_default().into();
                        }
                        pane.entries = results;
                        pane.rebuild_visual(o.group_by, pane.list_cols.max(1));
                        if let Some(s) = pane.search.as_mut() {
                            s.running = false;
                        }
                        this.say(format!("{n} result{}", plural(n)));
                    }
                }
                this.changed(cx);
            },
            cx,
        );
    }

    fn extract_archive_selection(&mut self, items: Vec<PathBuf>, dest: PathBuf, cx: &mut Context<Self>) {
        self.run_task(
            "Extracting…",
            move || {
                let mut out = Vec::new();
                for item in items {
                    let Some((archive, member)) = fsops::split_archive_member(&item) else { continue };
                    out.extend(fsops::extract_archive_members(&archive, std::slice::from_ref(&member), &dest)?);
                }
                Ok::<_, String>(out)
            },
            |this, res, cx| {
                match res {
                    Ok(paths) => {
                        this.reload_all();
                        this.pane_mut().select_paths(&paths);
                        this.say("Extracted from archive");
                    }
                    Err(e) => this.say(e),
                }
                this.changed(cx);
            },
            cx,
        );
    }

    // ----- preview -----------------------------------------------------------------------------

    pub fn update_preview(&mut self) {
        self.preview_seq = self.preview_seq.wrapping_add(1);
        if !self.cfg.preview {
            self.preview = None;
            return;
        }
        let pane = self.pane();
        let sel = pane.selected_entries();
        self.preview = match sel.as_slice() {
            [] => Some(PreviewData {
                title: pane.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or("/".into()).into(),
                rows: vec![("Items".into(), pane.entries.len().to_string().into())],
                text: None,
                image: None,
                icon: fsops::lookup_icon(&["folder".to_string()]),
                is_dir: true,
            }),
            [e] => {
                let mut rows: Vec<(SharedString, SharedString)> = vec![("Type".into(), e.kind.clone())];
                if !e.is_dir {
                    rows.push(("Size".into(), e.size_text.clone()));
                }
                rows.push(("Modified".into(), e.date_text.clone()));
                if self.cfg.tags && !e.tags.is_empty() {
                    rows.push((
                        "Tags".into(),
                        e.tags.iter().map(|t| t.to_string()).collect::<Vec<_>>().join(", ").into(),
                    ));
                }
                Some(PreviewData {
                    title: e.name.clone(),
                    rows,
                    text: if e.is_dir || self.pane().in_archive() { None } else { read_text_preview(&e.path, e.size) },
                    image: (e.is_image && !self.pane().in_archive() && e.size < 25 * 1024 * 1024).then(|| e.path.clone()),
                    icon: e.icon.clone(),
                    is_dir: e.is_dir,
                })
            }
            many => {
                let bytes: u64 = many.iter().map(|e| e.size).sum();
                Some(PreviewData {
                        title: format!("{} items selected", many.len()).into(),
                    rows: vec![("Size".into(), fsops::format_size(bytes).into())],
                    text: None,
                    image: None,
                    icon: None,
                    is_dir: false,
                })
            }
        };
    }

    pub fn enrich_preview(&mut self, cx: &mut Context<Self>) {
        if !self.cfg.preview {
            return;
        }
        let pane = self.pane();
        let sel = pane.selected_entries();
        let [e] = sel.as_slice() else { return };
        if e.is_dir {
            return;
        }
        let path = e.path.clone();
        let archive_member = pane.in_archive();
        let seq = self.preview_seq;
        self.spawn_bg(
            move || fsops::rich_preview(&path, archive_member),
            move |this, rich, cx| {
                if this.preview_seq != seq {
                    return;
                }
                if let Some(p) = this.preview.as_mut() {
                    if let Some(img) = rich.image {
                        p.image = Some(img);
                    }
                    if rich.text.is_some() {
                        p.text = rich.text;
                    }
                    for (k, v) in rich.rows {
                        if !p.rows.iter().any(|(a, _)| a.as_ref() == k) {
                            p.rows.push((k.into(), v.into()));
                        }
                    }
                }
                cx.notify();
            },
            cx,
        );
    }
}

pub fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

/// One file is named; several files stay a count.
pub fn named_items(paths: &[PathBuf]) -> String {
    if paths.len() == 1 {
        let name = paths[0]
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| paths[0].display().to_string());
        format!("\"{name}\"")
    } else {
        format!("{} items", paths.len())
    }
}

fn read_text_preview(path: &PathBuf, size: u64) -> Option<String> {
    if size == 0 || size > 50 * 1024 * 1024 {
        return None;
    }
    let mut buf = vec![0u8; 4096];
    let n = fs::File::open(path).ok()?.read(&mut buf).ok()?;
    buf.truncate(n);
    if buf.contains(&0) {
        return None;
    }
    let text = String::from_utf8_lossy(&buf).into_owned();
    Some(text.lines().take(40).collect::<Vec<_>>().join("\n"))
}

fn archive_drop_target(dest: &Path, pane: &crate::model::Pane) -> Option<(PathBuf, PathBuf)> {
    if dest.is_file() && fsops::is_archive(dest) {
        return Some((dest.to_path_buf(), PathBuf::new()));
    }
    if let Some((archive, member)) = fsops::split_archive_member(dest) {
        let inner = if dest == pane.display_path() {
            pane.archive_inner.clone().unwrap_or_default()
        } else {
            member
        };
        return Some((archive, inner));
    }
    if pane.in_archive() && (dest == pane.path || dest == pane.display_path()) {
        return Some((pane.path.clone(), pane.archive_inner.clone().unwrap_or_default()));
    }
    None
}

enum PickPath {
    Path(PathBuf),
    Cancelled,
    Missing,
}

fn picker_path(output: std::process::Output) -> PickPath {
    if !output.status.success() {
        return PickPath::Cancelled;
    }
    let path = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if path.is_empty() {
        PickPath::Cancelled
    } else {
        PickPath::Path(PathBuf::from(path))
    }
}

fn run_picker(bin: &str, args: &[&str]) -> Option<PickPath> {
    if !fsops::has_tool(bin) {
        return None;
    }
    match crate::cmd::Command::new(bin).args(args.iter().copied()).output() {
        Ok(output) => Some(picker_path(output)),
        Err(_) => None,
    }
}

fn pick_save_path(name: &str) -> PickPath {
    let start = fsops::home_dir().join(name);
    let start_s = start.to_string_lossy();
    let filename = format!("--filename={}", start.display());
    if let Some(picked) = run_picker("kdialog", &["--getsavefilename", start_s.as_ref(), "--title", "Export settings"]) {
        return picked;
    }
    if let Some(picked) = run_picker(
        "zenity",
        &["--file-selection", "--save", "--confirm-overwrite", "--title=Export settings", filename.as_str()],
    ) {
        return picked;
    }
    PickPath::Missing
}

fn pick_open_path() -> PickPath {
    if let Some(picked) = run_picker("kdialog", &["--getopenfilename", "--title", "Import settings"]) {
        return picked;
    }
    if let Some(picked) = run_picker("zenity", &["--file-selection", "--title=Import settings"]) {
        return picked;
    }
    PickPath::Missing
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn with_path(dir: &Path, body: impl FnOnce()) {
        let old = std::env::var_os("PATH");
        unsafe { std::env::set_var("PATH", dir) };
        body();
        match old {
            Some(v) => unsafe { std::env::set_var("PATH", v) },
            None => unsafe { std::env::remove_var("PATH") },
        }
    }

    fn write_picker(dir: &Path, name: &str, body: &str) {
        let path = dir.join(name);
        fs::write(&path, body).unwrap();
        let mut perms = fs::metadata(&path).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&path, perms).unwrap();
    }

    #[test]
    fn settings_picker_tries_kdialog_then_zenity_and_reports_when_missing() {
        let dir = std::env::temp_dir().join(format!("kfiles-picker-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        with_path(&dir, || {
            assert!(matches!(pick_open_path(), PickPath::Missing));
            assert!(matches!(pick_save_path("kfiles-settings.conf"), PickPath::Missing));
        });

        write_picker(&dir, "kdialog", "#!/bin/sh\necho /tmp/from-kdialog\n");
        with_path(&dir, || match pick_open_path() {
            PickPath::Path(path) => assert_eq!(path, PathBuf::from("/tmp/from-kdialog")),
            other => panic!("expected kdialog path, got {:?}", std::mem::discriminant(&other)),
        });

        fs::remove_file(dir.join("kdialog")).unwrap();
        write_picker(&dir, "zenity", "#!/bin/sh\necho /tmp/from-zenity\n");
        with_path(&dir, || match pick_save_path("kfiles-settings.conf") {
            PickPath::Path(path) => assert_eq!(path, PathBuf::from("/tmp/from-zenity")),
            other => panic!("expected zenity path, got {:?}", std::mem::discriminant(&other)),
        });

        let _ = fs::remove_dir_all(&dir);
    }
}
