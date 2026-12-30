//! Context menus (Dolphin-style, with submenus), command-bar dropdowns and modal dialogs.

use std::{cell::Cell, path::{Path, PathBuf}, sync::Arc};

use gpui::{
    Animation, AnimationExt, SpringAnimation, SpringConfig, ease_out_quint,
    AnyElement, Context, Div, IntoElement, MouseButton, MouseDownEvent, ObjectFit, Pixels, Point, SharedString, Stateful, Window,
    deferred, div, img, prelude::*, px, relative, rgb, rgba,
};

use crate::app::{FilesApp, plural};
use crate::fsops::{self, Conflict, SortKey};
use crate::model::*;
use crate::theme::{Theme, ThemeMode, mix, on_accent, wash};
use crate::ui::text_field;

const MENU_W: f32 = 312.0;

thread_local! {
    static DLG_FOCUS: Cell<(usize, usize)> = const { Cell::new((0, usize::MAX)) };
}

pub fn step_size(sizes: &[u32], cur: u32, dir: i32) -> u32 {
    let ix = sizes.iter().position(|s| *s >= cur).unwrap_or(0) as i32;
    sizes[(ix + dir).clamp(0, sizes.len() as i32 - 1) as usize]
}

pub fn icon_named(name: &str, size: f32, color: u32) -> Option<AnyElement> {
    let path = if name == "kfiles-appearance" {
        fsops::bundled_icon("kfiles-appearance", include_str!("../packaging/appearance.svg"))
    } else if name.starts_with('/') {
        let p = Path::new(name);
        p.is_file().then(|| fsops::prepare_icon(p).into())
    } else {
        // Symbolic icons are single-colour masks, so they stay sharp and can be tinted
        // to the menu text. Colour app icons have no symbolic twin and fall through.
        if name.ends_with("-symbolic") {
            fsops::lookup_icon(&[name.to_string()])
        } else {
            fsops::lookup_icon(&[format!("{name}-symbolic"), name.to_string()])
        }
    };
    path.and_then(|p| {
        let svg_file = p.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("svg"));
        let tint = (svg_file && (fsops::svg_is_monochrome(&p) || fsops::svg_uses_theme_paint(&p) || fsops::svg_is_single_paint(&p))).then_some(color);
        let shown = fsops::display_icon(&p, fsops::icon_raster_px(size), tint);
        if shown.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("png")) && !fsops::raster_has_ink(&shown) {
            return None;
        }
        Some(img(shown).w(px(size)).h(px(size)).flex_none().object_fit(ObjectFit::Contain).into_any_element())
    })
}

fn icon_fallbacks(name: &str) -> &'static [&'static str] {
    match name {
        "edit-rename" => &["document-edit", "edit"],
        "archive-insert" => &["package-x-generic", "application-zip", "archive-extract"],
        "view-sort" => &["view-sort-ascending", "view-sort-descending"],
        "view-list-icons" => &["view-list-details", "view-grid", "view-list-tree"],
        "view-list-details" => &["view-list-tree", "view-list-icons", "folder"],
        "view-filter" => &["edit-find", "view-filter-symbolic"],
        "edit-select-invert" => &["edit-select-all", "edit-select"],
        "edit" => &["configure", "document-edit", "application-menu"],
        "configure" => &["preferences-system", "settings-configure"],
        "document-properties" => &["document-properties-symbolic", "configure"],
        "quickopen" => &["system-search", "edit-find"],
        "edit-duplicate" => &["duplicate", "edit-copy"],
        _ => &[],
    }
}

pub fn icon_named_or(name: &str, size: f32, color: u32) -> AnyElement {
    if let Some(icon) = icon_named(name, size, color) {
        return icon;
    }
    for fallback in icon_fallbacks(name) {
        if let Some(icon) = icon_named(fallback, size, color) {
            return icon;
        }
    }
    // Last resort: the same name from Breeze, which ships the freedesktop action icons.
    for theme_name in [format!("{name}-symbolic"), name.to_string()] {
        if let Some(path) = fsops::lookup_icon_in("breeze", &theme_name).or_else(|| fsops::lookup_icon_in("breeze-dark", &theme_name)) {
            let tint = (fsops::svg_is_monochrome(&path) || fsops::svg_uses_theme_paint(&path) || fsops::svg_is_single_paint(&path)).then_some(color);
            let shown = fsops::display_icon(&path, fsops::icon_raster_px(size), tint);
            if fsops::raster_has_ink(&shown) {
                return img(shown).w(px(size)).h(px(size)).flex_none().object_fit(ObjectFit::Contain).into_any_element();
            }
        }
    }
    div()
        .w(px(size))
        .h(px(size))
        .flex()
        .items_center()
        .justify_center()
        .text_xs()
        .text_color(rgb(color))
        .child(name.chars().next().unwrap_or('•').to_uppercase().to_string())
        .into_any_element()
}

fn app_item(label: impl Into<SharedString>, action: MenuAction, bin: &str, fallback: &str) -> MenuItem {
    MenuItem::new(label, action).icon(fsops::icon_for_bin(bin).unwrap_or_else(|| fallback.to_string()))
}

fn service_menu_items(paths: &[PathBuf]) -> Vec<MenuItem> {
    let actions = crate::servicemenu::actions_for(paths);
    if actions.is_empty() {
        return Vec::new();
    }
    let items: Vec<MenuItem> = actions
        .into_iter()
        .map(|action| {
            let icon = if action.icon.is_empty() { "system-run".to_string() } else { action.icon.clone() };
            MenuItem::new(action.name.clone(), MenuAction::Service(Arc::new(action))).icon(icon)
        })
        .collect();
    if items.len() == 1 {
        items
    } else {
        vec![MenuItem::submenu("Actions", items).icon("system-run")]
    }
}

impl FilesApp {
    pub fn open_menu(&mut self, items: Vec<MenuItem>, pos: Point<Pixels>, cx: &mut Context<Self>) {
        self.menu_scroll.set_offset(gpui::Point::new(px(0.), px(0.)));
        self.menu_closed_at = None;
        self.menu = Some(Menu { pos, items, focus: None, open_sub: None, sub_focus: None });
        cx.notify();
    }

    // ----- menu contents -----------------------------------------------------------------------

    pub fn item_menu_items(&self) -> Vec<MenuItem> {
        let pane = self.pane();
        let sel = pane.selected_entries();
        let single = sel.len() == 1;
        if pane.in_trash() {
            let mut items = vec![MenuItem::new("Restore", MenuAction::Restore).icon("document-revert")];
            items.push(MenuItem::new("Restore to…", MenuAction::RestoreTo).icon("document-revert"));
            if self.cfg.menu_delete {
                items.push(MenuItem::new("Delete", MenuAction::DeletePermanent).icon("edit-delete").shortcut("Shift+Del"));
            }
            items.push(MenuItem::sep());
            items.push(MenuItem::new("Properties", MenuAction::Properties).icon("document-properties").shortcut("Alt+Enter"));
            return items;
        }
        let single_dir = single && sel[0].is_dir;
        let single_archive = single && fsops::is_archive(&sel[0].path);
        let mut v = vec![MenuItem::new("Open", MenuAction::Open).icon("document-open").shortcut("Enter")];
        if single_dir {
            let p = sel[0].path.clone();
            v.push(MenuItem::submenu(
                "Open in…",
                vec![
                    MenuItem::new("New Tab", MenuAction::OpenNewTab).icon("tab-new"),
                    MenuItem::new("New Window", MenuAction::OpenNewWindow).icon("window-new"),
                    MenuItem::new("Split View", MenuAction::OpenInSplit(p)).icon("view-split-left-right"),
                ],
            ).icon("document-open"));
        }
        if pane.search.is_some() || sel.iter().any(|e| e.path.parent() != Some(pane.path.as_path())) {
            v.push(MenuItem::new("Open Containing Folder", MenuAction::OpenContaining).icon("folder"));
        }
        if single && sel[0].is_symlink {
            v.push(MenuItem::new("Open Link Target", MenuAction::OpenLinkTarget).icon("insert-link"));
        }
        if self.cfg.menu_run && single && fsops::can_run(&sel[0].path) {
            v.push(MenuItem::new("Run", MenuAction::RunFile).icon("system-run"));
            if fsops::is_script(&sel[0].path) {
                v.push(MenuItem::new("Run in Terminal", MenuAction::RunInTerminal).icon("utilities-terminal"));
            }
        }
        if self.cfg.menu_mount && single && fsops::is_iso(&sel[0].path) {
            v.push(MenuItem::new("Mount", MenuAction::MountIso).icon("media-mount"));
        }
        let open_with_apps = if self.cfg.menu_open_with {
            let files: Vec<PathBuf> = sel.iter().filter(|e| !e.is_dir).map(|e| e.path.clone()).collect();
            fsops::apps_for_paths(&files)
        } else {
            Vec::new()
        };
        if !open_with_apps.is_empty() {
            let mut sub = open_with_apps
                .iter()
                .take(14)
                .map(|a| {
                    let mut item = MenuItem::new(a.name.clone(), MenuAction::OpenWith(Arc::new(a.clone())));
                    if let Some(icon) = a.icon.clone() {
                        item = item.icon(icon);
                    }
                    item
                })
                .collect::<Vec<_>>();
            sub.push(MenuItem::sep());
            sub.push(MenuItem::new("Set as default app", MenuAction::SetDefaultApp).icon("application-default-icon"));
            v.push(MenuItem::submenu("Open With", sub).icon("document-open"));
        }
        if single_dir && self.cfg.menu_terminal {
            let term = fsops::first_tool(&["konsole", "gnome-terminal", "kitty", "alacritty", "wezterm", "foot", "xterm"]).unwrap_or("konsole");
            v.push(app_item("Open Terminal Here", MenuAction::OpenTerminalHere, term, "utilities-terminal"));
        }
        v.push(MenuItem::sep());
        v.push(MenuItem::new("Cut", MenuAction::Cut).icon("edit-cut").shortcut("Ctrl+X"));
        v.push(MenuItem::new("Copy", MenuAction::Copy).icon("edit-copy").shortcut("Ctrl+C"));
        if single_dir {
            v.push(MenuItem::new("Paste into Folder", MenuAction::PasteInto(sel[0].path.clone())).icon("edit-paste"));
        } else {
            v.push(MenuItem::new("Paste", MenuAction::Paste).icon("edit-paste").shortcut("Ctrl+V"));
        }
        if self.cfg.menu_duplicate {
            v.push(MenuItem::new("Duplicate", MenuAction::Duplicate).icon("edit-duplicate"));
        }
        if !pane.in_archive() && pane.search.is_none() && !fsops::is_home_page(&pane.path) {
            v.push(MenuItem::new("Create link", MenuAction::CreateLink).icon("insert-link"));
            v.push(MenuItem::new("New folder with selection", MenuAction::NewFolderWithSelection).icon("folder-new"));
            v.push(MenuItem::submenu("Copy to…", self.transfer_dest_items(false)).icon("edit-copy"));
            v.push(MenuItem::submenu("Move to…", self.transfer_dest_items(true)).icon("edit-cut"));
        }
        if self.tab().panes.len() > 1 {
            v.push(MenuItem::new("Copy to Other Pane", MenuAction::CopyToOther).shortcut("Alt+C"));
            v.push(MenuItem::new("Move to Other Pane", MenuAction::MoveToOther).shortcut("Alt+M"));
        }
        v.push(MenuItem::sep());
        v.push(MenuItem::new(if sel.len() > 1 { "Rename…" } else { "Rename…" }, MenuAction::Rename).icon("edit-rename").shortcut("F2").enabled(!sel.is_empty()));
        v.push(MenuItem::new("Move to Trash", MenuAction::Trash).icon("user-trash").shortcut("Del"));
        if self.cfg.menu_delete {
            v.push(MenuItem::new("Delete permanently", MenuAction::DeletePermanent).icon("edit-delete").shortcut("Shift+Del"));
        }
        v.push(MenuItem::sep());
        if self.cfg.menu_compress {
            v.push(MenuItem::submenu("Compress", self.compress_menu_items()).icon("archive-insert"));
            if single_archive {
                v.push(MenuItem::new("Extract Here", MenuAction::Extract).icon("archive-extract"));
                v.push(MenuItem::new("Extract To…", MenuAction::ExtractTo).icon("archive-extract"));
                if fsops::has_tool("ark") {
                    v.push(app_item("Open with Ark", MenuAction::PlayWith("ark"), "ark", "ark"));
                }
            }
        }
        if self.cfg.menu_media && single && !pane.in_archive() {
            let path = &sel[0].path;
            if fsops::is_media(path) || sel[0].is_image {
                let mut sub = Vec::new();
                if fsops::has_tool("mediainfo-gui") {
                    sub.push(app_item("Open with MediaInfo", MenuAction::PlayWith("mediainfo-gui"), "mediainfo-gui", "mediainfo"));
                }
                if fsops::is_media(path) {
                    if !self.cfg.menu_open_with {
                        if fsops::has_tool("vlc") {
                            sub.push(app_item("Play with VLC", MenuAction::PlayWith("vlc"), "vlc", "vlc"));
                        }
                        if fsops::has_tool("mpv") {
                            sub.push(app_item("Play with mpv", MenuAction::PlayWith("mpv"), "mpv", "mpv"));
                        }
                    }
                    if fsops::is_video(path) && fsops::has_tool("ffmpeg") {
                        sub.push(MenuItem::new("Extract audio", MenuAction::ExtractAudio).icon("audio-x-generic"));
                    }
                }
                if !sub.is_empty() {
                    let icon = fsops::icon_for_bin("mediainfo-gui").unwrap_or_else(|| "applications-multimedia".into());
                    v.push(MenuItem::submenu("Media", sub).icon(icon));
                }
            }
        }
        if self.cfg.menu_image && single && sel[0].is_image && !pane.in_archive() {
            let mut sub = vec![
                MenuItem::new("Rotate left", MenuAction::RotateLeft).icon("object-rotate-left"),
                MenuItem::new("Rotate right", MenuAction::RotateRight).icon("object-rotate-right"),
                MenuItem::new("Set as wallpaper", MenuAction::SetWallpaper).icon("preferences-desktop-wallpaper"),
            ];
            if !self.cfg.menu_open_with && fsops::has_tool("gwenview") {
                sub.push(app_item("Open with Gwenview", MenuAction::PlayWith("gwenview"), "gwenview", "gwenview"));
            }
            v.push(MenuItem::submenu("Image", sub).icon(fsops::icon_for_bin("gwenview").unwrap_or_else(|| "image-x-generic".into())));
        }
        if self.cfg.menu_editor && !self.cfg.menu_open_with && single && !sel[0].is_dir && !pane.in_archive() {
            if let Some(bin) = fsops::first_tool(&["kate", "kwrite", "code", "codium", "gedit", "xed", "mousepad"]) {
                let name = match bin {
                    "kate" => "Kate",
                    "kwrite" => "KWrite",
                    "code" | "codium" => "Visual Studio Code",
                    "gedit" => "Text Editor",
                    "xed" => "Text Editor",
                    "mousepad" => "Mousepad",
                    _ => bin,
                };
                v.push(app_item(format!("Open with {name}"), MenuAction::OpenEditor, bin, "accessories-text-editor"));
            }
        }
        if self.cfg.menu_share && !pane.in_archive() {
            let mut share = Vec::new();
            if fsops::has_tool("kdeconnect-handler") {
                share.push(app_item("Send with KDE Connect", MenuAction::SendDevice, "kdeconnect-handler", "kdeconnect"));
            }
            if let Some(bin) = fsops::bluetooth_send_tool() {
                share.push(app_item("Send with Bluetooth", MenuAction::ShareBluetooth, bin, "bluetooth"));
            }
            if share.len() == 1 {
                v.push(share.remove(0));
            } else if !share.is_empty() {
                v.push(MenuItem::submenu("Share", share).icon("document-share"));
            }
        }
        if self.cfg.menu_email && !pane.in_archive() && fsops::has_tool("xdg-email") {
            v.push(MenuItem::new("Send by Email", MenuAction::ShareEmail).icon("mail-send"));
        }
        if sel.len() == 2 && !pane.in_archive() {
            if let Some(cmp) = fsops::first_tool(&["meld", "kompare", "kdiff3"]) {
                let name = match cmp {
                    "kompare" => "Kompare",
                    "kdiff3" => "KDiff3",
                    _ => "Meld",
                };
                v.push(app_item(format!("Compare with {name}"), MenuAction::CompareFiles, cmp, "document-open"));
            }
        }
        if self.cfg.menu_copy_name {
            v.push(MenuItem::new("Copy file name", MenuAction::CopyName).icon("edit-copy"));
        }
        if self.cfg.menu_copy_path {
            v.push(MenuItem::new("Copy path", MenuAction::CopyPath).icon("edit-copy").shortcut("Ctrl+Shift+C"));
        }
        let advanced = self.advanced_menu_items(&sel, pane.in_archive());
        if !advanced.is_empty() {
            v.push(MenuItem::submenu("Advanced", advanced).icon("configure"));
        }
        if self.cfg.tags {
            let mut tags: Vec<MenuItem> = self
                .all_tag_names()
                .into_iter()
                .map(|name| {
                    let all = !sel.is_empty() && sel.iter().all(|e| e.tags.iter().any(|t| t.eq_ignore_ascii_case(&name)));
                    let color = fsops::tag_color(&name);
                    MenuItem::new(name.clone(), MenuAction::Tag(name)).checked(all).color(color)
                })
                .collect();
            tags.push(MenuItem::sep());
            tags.push(MenuItem::new("Edit Tags…", MenuAction::EditTags).icon("tag"));
            v.push(MenuItem::submenu("Assign Tags", tags).icon("tag"));
        }
        if single_dir {
            let p = sel[0].path.clone();
            if self.cfg.pins.contains(&p) {
                v.push(MenuItem::new("Remove from Places", MenuAction::Unpin(p)).icon("bookmark-remove"));
            } else {
                v.push(MenuItem::new("Add to Places", MenuAction::Pin(p)).icon("bookmark-new"));
            }
            if !pane.in_archive() {
                v.push(MenuItem::submenu(
                    "Icon",
                    vec![
                        MenuItem::new("Set Icon…", MenuAction::SetFolderIcon).icon("folder"),
                        MenuItem::new("Reset Icon", MenuAction::ClearFolderIcon).icon("edit-clear"),
                    ],
                ).icon("folder"));
            }
        }
        let service_paths: Vec<PathBuf> = sel.iter().map(|e| e.path.clone()).collect();
        v.extend(service_menu_items(&service_paths));
        v.push(MenuItem::sep());
        v.push(MenuItem::new("Properties", MenuAction::Properties).icon("document-properties").shortcut("Alt+Enter"));
        v
    }

    pub fn background_menu_items(&self) -> Vec<MenuItem> {
        let pane = self.pane();
        let mut v = Vec::new();
        if pane.in_trash() {
            v.push(MenuItem::new("Empty Trash", MenuAction::EmptyTrash).icon("trash-empty"));
            v.push(MenuItem::sep());
        } else if !fsops::is_home_page(&pane.path) {
            v.push(MenuItem::submenu("Create New", self.new_menu_items()).icon("list-add"));
            v.push(MenuItem::sep());
            v.push(MenuItem::new("Paste", MenuAction::Paste).icon("edit-paste").shortcut("Ctrl+V"));
            v.push(MenuItem::new("Undo", MenuAction::Undo).icon("edit-undo").shortcut("Ctrl+Z").enabled(!self.undo.is_empty()));
            v.push(MenuItem::new("Redo", MenuAction::Redo).icon("edit-redo").shortcut("Ctrl+Shift+Z").enabled(!self.redo.is_empty()));
            v.push(MenuItem::sep());
        }
        v.push(MenuItem::submenu("Sort By", self.sort_menu_items()).icon("view-sort"));
        v.push(MenuItem::submenu("View Mode", self.view_mode_items()).icon("view-list-icons"));
        v.push(MenuItem::submenu("Filter", self.filter_menu_items()).icon("view-filter"));
        v.push(MenuItem::new("Show Hidden Files", MenuAction::ToggleHidden).shortcut("Ctrl+H").checked(self.cfg.show_hidden));
        v.push(MenuItem::sep());
        if self.cfg.menu_terminal {
            let term = fsops::first_tool(&["konsole", "gnome-terminal", "kitty", "alacritty", "wezterm", "foot", "xterm"]).unwrap_or("konsole");
            v.push(app_item("Open Terminal Here", MenuAction::OpenTerminal, term, "utilities-terminal").shortcut("F4"));
        }
        v.push(MenuItem::new("Select by Name…", MenuAction::SelectByName).icon("edit-select-all"));
        let folder = pane.path.clone();
        if folder.is_dir() {
            v.extend(service_menu_items(&[folder]));
        }
        v.push(MenuItem::new("Refresh", MenuAction::Refresh).icon("view-refresh").shortcut("F5"));
        if !pane.in_archive() && !fsops::is_home_page(&pane.path) {
            v.push(MenuItem::new("Disk Usage", MenuAction::DiskUsage).icon("drive-harddisk"));
        }
        if self.cfg.show_network {
            if let Some(uri) = fsops::remote_uri_for(&pane.path) {
                if self.cfg.network_places.iter().any(|u| u == &uri) {
                    v.push(MenuItem::new("Remove from Network", MenuAction::UnpinRemote(uri)).icon("bookmark-remove"));
                } else {
                    v.push(MenuItem::new("Add to Network", MenuAction::OpenRemote(uri)).icon("bookmark-new"));
                }
            }
        }
        v.push(MenuItem::sep());
        v.push(MenuItem::new("Properties", MenuAction::Properties).icon("document-properties").shortcut("Alt+Enter"));
        v
    }

    fn transfer_dest_items(&self, cut: bool) -> Vec<MenuItem> {
        let here = self.pane().path.clone();
        let selected = self.pane().selected_paths();
        let mut seen = Vec::new();
        let mut items = Vec::new();
        let push = |path: PathBuf, items: &mut Vec<MenuItem>, seen: &mut Vec<PathBuf>| {
            if !path.is_dir() || path == here || selected.iter().any(|p| p == &path) || seen.contains(&path) {
                return;
            }
            seen.push(path.clone());
            let label = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.display().to_string());
            let action = if cut { MenuAction::MoveTo(path) } else { MenuAction::CopyTo(path) };
            items.push(MenuItem::new(label, action).icon("folder"));
        };
        for pin in &self.cfg.pins {
            push(pin.clone(), &mut items, &mut seen);
        }
        for dir in &self.cfg.recent_dirs {
            push(dir.clone(), &mut items, &mut seen);
        }
        if !items.is_empty() {
            items.push(MenuItem::sep());
        }
        items.push(MenuItem::new("Choose folder…", if cut { MenuAction::MoveToPick } else { MenuAction::CopyToPick }).icon("folder"));
        items
    }

    fn advanced_menu_items(&self, sel: &[&crate::fsops::Entry], in_archive: bool) -> Vec<MenuItem> {
        let mut items = Vec::new();
        if in_archive {
            return items;
        }
        if self.cfg.menu_checksums && sel.iter().any(|e| !e.is_dir) {
            items.push(MenuItem::submenu(
                "Checksums",
                vec![
                    MenuItem::new("Copy MD5", MenuAction::CopyHash("md5")),
                    MenuItem::new("Copy SHA-1", MenuAction::CopyHash("sha1")),
                    MenuItem::new("Copy SHA-256", MenuAction::CopyHash("sha256")),
                ],
            ).icon("document-properties"));
        }
        if self.cfg.menu_hex && sel.len() == 1 && !sel[0].is_dir {
            items.push(MenuItem::new("Hex dump…", MenuAction::HexDump).icon("text-x-hex"));
        }
        if self.cfg.menu_copy_uri {
            items.push(MenuItem::new("Copy as URI", MenuAction::CopyUri).icon("edit-copy"));
        }
        if self.cfg.menu_exec && sel.iter().any(|e| e.path.is_file() && !fsops::is_executable(&e.path)) {
            items.push(MenuItem::new("Make Executable", MenuAction::MakeExecutable).icon("application-x-executable"));
        }
        items
    }

    pub fn compress_menu_items(&self) -> Vec<MenuItem> {
        let mut items = vec![MenuItem::new("ZIP", MenuAction::CompressAs("zip"))];
        if fsops::has_tool("tar") {
            items.push(MenuItem::new("Tar", MenuAction::CompressAs("tar")));
            items.push(MenuItem::new("Tar.gz", MenuAction::CompressAs("tgz")));
        }
        if fsops::has_tool("7z") {
            items.push(MenuItem::new("7z", MenuAction::CompressAs("7z")));
        }
        items
    }

    pub fn new_menu_items(&self) -> Vec<MenuItem> {
        vec![
            MenuItem::new("Folder…", MenuAction::NewFolder).icon("folder-new").shortcut("Ctrl+Shift+N"),
            MenuItem::new("Text File…", MenuAction::NewText).icon("text-plain"),
            MenuItem::new("Empty File…", MenuAction::NewFile).icon("document-new").shortcut("Ctrl+Alt+N"),
        ]
    }

    pub fn sort_menu_items(&self) -> Vec<MenuItem> {
        let k = self.cfg.sort_key;
        vec![
            MenuItem::new("Name", MenuAction::SortBy(SortKey::Name)).checked(k == SortKey::Name),
            MenuItem::new("Size", MenuAction::SortBy(SortKey::Size)).checked(k == SortKey::Size),
            MenuItem::new("Date Modified", MenuAction::SortBy(SortKey::Modified)).checked(k == SortKey::Modified),
            MenuItem::new("Created", MenuAction::SortBy(SortKey::Created)).checked(k == SortKey::Created),
            MenuItem::new("Accessed", MenuAction::SortBy(SortKey::Accessed)).checked(k == SortKey::Accessed),
            MenuItem::new("Type", MenuAction::SortBy(SortKey::Kind)).checked(k == SortKey::Kind),
            MenuItem::new("Rating", MenuAction::SortBy(SortKey::Rating)).checked(k == SortKey::Rating),
            MenuItem::new("Tags", MenuAction::SortBy(SortKey::Tags)).checked(k == SortKey::Tags),
            MenuItem::new("Comment", MenuAction::SortBy(SortKey::Comment)).checked(k == SortKey::Comment),
            MenuItem::sep(),
            MenuItem::new("Ascending", MenuAction::SortAsc(true)).checked(self.cfg.sort_asc),
            MenuItem::new("Descending", MenuAction::SortAsc(false)).checked(!self.cfg.sort_asc),
            MenuItem::new("Oldest First", MenuAction::SortAsc(true)).checked(self.cfg.sort_asc),
            MenuItem::new("Newest First", MenuAction::SortAsc(false)).checked(!self.cfg.sort_asc),
            MenuItem::sep(),
            MenuItem::new("Folders First", MenuAction::ToggleFoldersFirst).checked(self.cfg.folders_first),
            MenuItem::new("Hidden Files Last", MenuAction::ToggleHiddenLast).checked(self.cfg.hidden_last),
            MenuItem::sep(),
            MenuItem::new("Group by name", MenuAction::GroupBy(GroupBy::Name)).checked(self.cfg.group_by == GroupBy::Name),
            MenuItem::new("Group by date", MenuAction::GroupBy(GroupBy::Modified)).checked(self.cfg.group_by == GroupBy::Modified),
            MenuItem::new("Group by type", MenuAction::GroupBy(GroupBy::Kind)).checked(self.cfg.group_by == GroupBy::Kind),
            MenuItem::new("Group by size", MenuAction::GroupBy(GroupBy::Size)).checked(self.cfg.group_by == GroupBy::Size),
            MenuItem::new("Don't group", MenuAction::GroupBy(GroupBy::None)).checked(self.cfg.group_by == GroupBy::None),
        ]
    }

    fn view_mode_items(&self) -> Vec<MenuItem> {
        vec![
            MenuItem::new("Details", MenuAction::SetView(ViewMode::Details)).checked(self.cfg.view == ViewMode::Details).shortcut("Ctrl+1"),
            MenuItem::new("Icons", MenuAction::SetView(ViewMode::Grid)).checked(self.cfg.view == ViewMode::Grid).shortcut("Ctrl+2"),
            MenuItem::new("Columns", MenuAction::SetView(ViewMode::Columns)).checked(self.cfg.view == ViewMode::Columns).shortcut("Ctrl+3"),
            MenuItem::new("List", MenuAction::SetView(ViewMode::List)).checked(self.cfg.view == ViewMode::List).shortcut("Ctrl+4"),
            MenuItem::new("Cards", MenuAction::SetView(ViewMode::Cards)).checked(self.cfg.view == ViewMode::Cards).shortcut("Ctrl+5"),
            MenuItem::new("Adaptive", MenuAction::SetView(ViewMode::Adaptive)).checked(self.cfg.view == ViewMode::Adaptive).shortcut("Ctrl+6"),
        ]
    }

    fn filter_menu_items(&self) -> Vec<MenuItem> {
        let current = self.pane().type_filter;
        vec![
            MenuItem::new("All items", MenuAction::FilterType(TypeFilter::All)).checked(current == TypeFilter::All),
            MenuItem::new("Folders", MenuAction::FilterType(TypeFilter::Folders)).checked(current == TypeFilter::Folders),
            MenuItem::new("Images", MenuAction::FilterType(TypeFilter::Images)).checked(current == TypeFilter::Images),
            MenuItem::new("Videos", MenuAction::FilterType(TypeFilter::Videos)).checked(current == TypeFilter::Videos),
        ]
    }

    pub fn view_menu_items(&self) -> Vec<MenuItem> {
        let mut v = self.view_mode_items();
        v.push(MenuItem::sep());
        v.push(MenuItem::submenu("Filter", self.filter_menu_items()).icon("view-filter"));
        v.push(MenuItem::new("Show Hidden Files", MenuAction::ToggleHidden).checked(self.cfg.show_hidden).shortcut("Ctrl+H"));
        v.push(MenuItem::new("Information Panel", MenuAction::TogglePreview).checked(self.cfg.preview).shortcut("F11"));
        v.push(MenuItem::new("Folders Panel", MenuAction::ToggleFoldersPanel).checked(self.cfg.folders_panel).shortcut("F7"));
        v.push(MenuItem::new("Split View", MenuAction::ToggleDual).checked(self.tab().panes.len() > 1).shortcut("F3"));
        v.push(MenuItem::sep());
        v.push(MenuItem::new("Configure kfiles…", MenuAction::Settings).icon("configure").shortcut("Ctrl+,"));
        v
    }

    pub fn device_menu_items(&self, d: &fsops::Drive) -> Vec<MenuItem> {
        let mut v = Vec::new();
        if d.mounted {
            v.push(MenuItem::new("Open", MenuAction::OpenPath(d.path.clone())).icon("document-open"));
            v.push(MenuItem::new("Open in New Tab", MenuAction::OpenPathNewTab(d.path.clone())).icon("tab-new"));
            v.push(MenuItem::new("Open in Split View", MenuAction::OpenInSplit(d.path.clone())).icon("view-split-left-right"));
            if let (Some(dev), true) = (d.device.clone(), d.removable || !d.path.starts_with("/home") && d.path != std::path::Path::new("/")) {
                v.push(MenuItem::sep());
                if d.removable {
                    v.push(MenuItem::new("Safely Remove", MenuAction::EjectDevice(dev.clone())).icon("media-eject"));
                }
                v.push(MenuItem::new("Unmount", MenuAction::UnmountDevice(dev)).icon("media-playback-stop"));
            }
        } else if let Some(dev) = d.device.clone() {
            v.push(MenuItem::new("Mount", MenuAction::MountDevice(dev)).icon("media-mount"));
        }
        v
    }

    pub fn sidebar_menu_items(&self, path: PathBuf) -> Vec<MenuItem> {
        let mut v = vec![
            MenuItem::new("Open", MenuAction::OpenPath(path.clone())).icon("document-open"),
            MenuItem::new("Open in New Tab", MenuAction::OpenPathNewTab(path.clone())).icon("tab-new"),
            MenuItem::new("Open in Split View", MenuAction::OpenInSplit(path.clone())).icon("view-split-left-right"),
            MenuItem::sep(),
        ];
        if self.cfg.pins.contains(&path) {
            v.push(MenuItem::new("Remove from Places", MenuAction::Unpin(path)).icon("bookmark-remove"));
        } else {
            v.push(MenuItem::new("Add to Places", MenuAction::Pin(path)).icon("bookmark-new"));
        }
        v
    }

    // ----- dispatch ----------------------------------------------------------------------------

    pub fn run_menu_action(&mut self, a: MenuAction, cx: &mut Context<Self>) {
        self.note_menu_closed();
        crate::dbg_log!("menu action");
        match a {
            MenuAction::Open => self.open_selected(cx),
            MenuAction::OpenNewWindow => self.open_new_window_selected(cx),
            MenuAction::OpenContaining => self.open_containing(cx),
            MenuAction::OpenLinkTarget => self.open_link_target(cx),
            MenuAction::RunFile => self.run_selected(cx),
            MenuAction::RunInTerminal => self.run_selected_in_terminal(cx),
            MenuAction::MountIso => self.mount_selected_iso(cx),
            MenuAction::Duplicate => self.duplicate_selected(cx),
            MenuAction::PasteInto(p) => self.paste_into(p, cx),
            MenuAction::ExtractTo => self.pick_folder(cx),
            MenuAction::MakeExecutable => self.make_selected_executable(cx),
            MenuAction::InvertSelection => self.invert_selection(cx),
            MenuAction::ShareBluetooth => self.share_bluetooth(cx),
            MenuAction::ShareEmail => self.share_email(cx),
            MenuAction::SetDefaultApp => self.set_default_app_selected(cx),
            MenuAction::CopyUri => self.copy_uri(cx),
            MenuAction::OpenNewTab => {
                if let Some(e) = self.pane().selected_entries().first().filter(|e| e.is_dir) {
                    let p = e.path.clone();
                    self.new_tab_at(p, cx);
                }
            }
            MenuAction::OpenInSplit(p) => self.open_in_split(p, cx),
            MenuAction::OpenPath(p) => self.open_crumb(p, cx),
            MenuAction::OpenPathNewTab(p) => self.new_tab_at(p, cx),
            MenuAction::OpenWith(app) => self.open_with(app, cx),
            MenuAction::OpenTerminal => self.open_terminal(cx),
            MenuAction::Cut => self.copy_selection(true, cx),
            MenuAction::Copy => self.copy_selection(false, cx),
            MenuAction::Paste => self.paste(cx),
            MenuAction::Rename => self.begin_rename(cx),
            MenuAction::Trash => self.trash_selected(cx),
            MenuAction::DeletePermanent => self.ask_delete_permanent(cx),
            MenuAction::NewFolder => self.new_item(NewKind::Folder, cx),
            MenuAction::NewFolderWithSelection => self.new_folder_with_selection(cx),
            MenuAction::CreateLink => self.create_links_selected(cx),
            MenuAction::CopyTo(dest) => self.transfer_selected_to(dest, false, cx),
            MenuAction::MoveTo(dest) => self.transfer_selected_to(dest, true, cx),
            MenuAction::CopyToPick => self.pick_transfer_folder(false, cx),
            MenuAction::MoveToPick => self.pick_transfer_folder(true, cx),
            MenuAction::NewFile => self.new_item(NewKind::File, cx),
            MenuAction::NewText => self.new_item(NewKind::Text, cx),
            MenuAction::Properties => self.open_properties(cx),
            MenuAction::CopyPath => self.copy_path(cx),
            MenuAction::Pin(p) => self.pin(p, cx),
            MenuAction::Unpin(p) => self.unpin(&p, cx),
            MenuAction::CompressAs(kind) => self.compress_selected_as(kind, cx),
            MenuAction::OpenRemote(uri) => {
                self.remember_network_place(uri.clone());
                self.open_network_place(uri, cx);
            }
            MenuAction::UnpinRemote(uri) => self.forget_network_place(&uri, cx),
            MenuAction::Extract => self.extract_selected(cx),
            MenuAction::Tag(t) => self.toggle_tag(&t, cx),
            MenuAction::EditTags => self.open_tag_editor(cx),
            MenuAction::DiskUsage => self.open_disk_usage(cx),
            MenuAction::SetFolderIcon => self.set_folder_icon(cx),
            MenuAction::ClearFolderIcon => self.clear_folder_icon(cx),
            MenuAction::Restore => self.restore_selected(cx),
            MenuAction::RestoreTo => self.restore_to(cx),
            MenuAction::Service(action) => {
                let mut paths = self.pane().selected_paths();
                if paths.is_empty() {
                    paths.push(self.pane().path.clone());
                }
                if let Err(e) = crate::servicemenu::run(&action, &paths) {
                    self.say(e);
                    cx.notify();
                }
            }
            MenuAction::EmptyTrash => self.empty_trash(cx),
            MenuAction::SortBy(k) => {
                if self.cfg.sort_key != k {
                    self.set_sort(k, cx);
                }
            }
            MenuAction::SortAsc(asc) => {
                if self.cfg.sort_asc != asc {
                    let k = self.cfg.sort_key;
                    self.set_sort(k, cx);
                }
            }
            MenuAction::ToggleFoldersFirst => {
                self.cfg.folders_first = !self.cfg.folders_first;
                self.after_cfg_change(cx);
            }
            MenuAction::ToggleHiddenLast => {
                self.cfg.hidden_last = !self.cfg.hidden_last;
                self.after_cfg_change(cx);
            }
            MenuAction::SetView(v) => self.set_view(v, cx),
            MenuAction::GroupBy(g) => self.set_group(g, cx),
            MenuAction::BulkRename => self.open_bulk_rename(cx),
            MenuAction::SearchContents => self.start_content_search(cx),
            MenuAction::CopyToOther => self.to_other_pane(false, cx),
            MenuAction::MoveToOther => self.to_other_pane(true, cx),
            MenuAction::TogglePreview => self.toggle_preview(cx),
            MenuAction::ToggleDual => self.toggle_dual(cx),
            MenuAction::ToggleFoldersPanel => {
                self.cfg.folders_panel = !self.cfg.folders_panel;
                self.last_revealed = None;
                self.cfg.save();
                self.changed(cx);
            }
            MenuAction::ToggleHidden => self.toggle_hidden(cx),
            MenuAction::Refresh => self.refresh(cx),
            MenuAction::Undo => self.undo(cx),
            MenuAction::Redo => self.redo(cx),
            MenuAction::SelectAll => self.select_all(cx),
            MenuAction::SelectByName => self.open_select_pattern(cx),
            MenuAction::FilterType(filter) => self.set_type_filter(filter, cx),
            MenuAction::GoBack => self.go_back(cx),
            MenuAction::GoForward => self.go_forward(cx),
            MenuAction::GoUp => self.go_up(cx),
            MenuAction::NewTab => self.new_tab(cx),
            MenuAction::CloseTab => {
                let i = self.active;
                self.close_tab(i, cx);
            }
            MenuAction::ReopenTab => self.reopen_tab(cx),
            MenuAction::SmartExtract => self.smart_extract(cx),
            MenuAction::HomePage => self.navigate(fsops::home_page(), cx),
            MenuAction::RotateLeft => self.rotate_selected(false, cx),
            MenuAction::RotateRight => self.rotate_selected(true, cx),
            MenuAction::SetWallpaper => self.set_wallpaper_selected(cx),
            MenuAction::PlayWith(bin) => self.play_with(bin, cx),
            MenuAction::ExtractAudio => self.extract_audio_selected(cx),
            MenuAction::CopyHash(kind) => self.copy_hash(kind, cx),
            MenuAction::CopyName => self.copy_name(cx),
            MenuAction::OpenEditor => self.open_in_editor(cx),
            MenuAction::SendDevice => self.send_to_device(cx),
            MenuAction::HexDump => self.show_hex_dump(cx),
            MenuAction::CompareFiles => self.compare_selected(cx),
            MenuAction::OpenTerminalHere => self.open_terminal_here(cx),
            MenuAction::ZoomIn => self.zoom(1, cx),
            MenuAction::ZoomOut => self.zoom(-1, cx),
            MenuAction::ZoomReset => self.zoom_reset(cx),
            MenuAction::StatusCenter => {
                self.status_center = !self.status_center;
                cx.notify();
            }
            MenuAction::MountDevice(dev) => self.mount_device(dev, cx),
            MenuAction::UnmountDevice(dev) => self.unmount_device(dev, false, cx),
            MenuAction::EjectDevice(dev) => self.unmount_device(dev, true, cx),
            MenuAction::Settings => {
                if matches!(self.dialog.as_ref(), Some(Dialog::Settings)) {
                    self.dialog = None;
                } else {
                    self.set_dialog(Dialog::Settings);
                }
                cx.notify();
            }
            MenuAction::Noop => cx.notify(),
        }
    }

    fn menu_height(items: &[MenuItem]) -> f32 {
        let mut h = 12.0;
        for item in items {
            h += if item.is_sep() { 13.0 } else { 40.0 };
        }
        h
    }

    fn row_top(items: &[MenuItem], index: usize) -> f32 {
        let mut y = 6.0;
        for item in items.iter().take(index) {
            y += if item.is_sep() { 13.0 } else { 40.0 };
        }
        y
    }

    // ----- menu rendering ----------------------------------------------------------------------

    fn menu_panel(
        &self,
        items: &[MenuItem],
        focus: Option<usize>,
        level: u8,
        open_sub: Option<usize>,
        sub_focus: Option<usize>,
        flip: bool,
        menu_y: f32,
        scroll_y: f32,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let t = self.theme;
        // Keep the menu inside the window. The sort menu is taller than a short
        // window, and an overflowing menu lets the click fall through to the listing.
        let max_h = (self.vh - 16.0).max(120.0);
        let content_h = Self::menu_height(items);
        let panel_h = content_h.min(max_h);
        let mut panel = div()
            .id(("menu-panel", level as usize))
            .flex()
            .flex_col()
            .flex_none()
            .w(px(MENU_W))
            .when(level == 1, |d| d.h(px(panel_h)).max_h(px(panel_h)).overflow_y_scroll())
            .overflow_x_hidden()
            .p_1p5()
            .rounded_xl()
            .bg(wash(t.menu, self.cfg.menu_alpha()))
            .border_1()
            .border_color(wash(t.border, 0.85))
            .shadow_lg()
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation());

        for (i, item) in items.iter().enumerate() {
            let Some(action) = item.action.clone() else {
                panel = panel.child(div().h(px(1.)).mx_3().my_1p5().bg(wash(t.border, 0.9)));
                continue;
            };
            let enabled = item.enabled;
            let focused = focus == Some(i);
            let has_sub = item.has_sub();
            let icon_color = if enabled { t.text } else { mix(t.text, t.menu, 0.55) };
            let icon = item.icon.as_deref().map(|n| icon_named_or(n, 24., icon_color));
            let well = div()
                .w(px(32.))
                .h(px(32.))
                .flex_none()
                .rounded_md()
                .flex()
                .items_center()
                .justify_center()
                .bg(wash(t.hover, 0.9))
                .children(icon)
                .when(item.icon.is_none() && item.color.is_none(), |d| {
                    d.child(div().w(px(6.)).h(px(6.)).rounded_full().bg(rgb(if item.checked { t.accent } else { t.dim })))
                })
                .when_some(item.color, |d, c| d.child(div().w(px(10.)).h(px(10.)).rounded_full().bg(rgb(c))));

            let id_name: &'static str = if level == 0 { "mi" } else { "ms" };
            let mut row = div()
                .id((id_name, i))
                .relative()
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .h(px(40.))
                .px_2()
                .rounded_lg()
                .text_color(rgb(if enabled { t.text } else { mix(t.text, t.menu, 0.55) }))
                .when(focused && enabled, |d| d.bg(wash(t.selected, (self.cfg.menu_alpha() + 0.18).min(1.0))))
                .child(well)
                .child(div().flex_1().truncate().child(item.label.clone()));
            if item.checked && item.color.is_none() {
                row = row.child(
                    div()
                        .flex_none()
                        .px_1p5()
                        .h(px(18.))
                        .rounded_full()
                        .bg(wash(t.accent, 0.22))
                        .text_xs()
                        .text_color(rgb(t.accent))
                        .child("On"),
                );
            }
            if let Some(sc) = item.shortcut {
                row = row.child(
                    div()
                        .flex_none()
                        .px_1p5()
                        .h(px(20.))
                        .rounded_md()
                        .bg(wash(t.hover, 0.95))
                        .text_xs()
                        .text_color(rgb(t.dim))
                        .child(sc),
                );
            }
            if has_sub {
                row = row.child(div().flex_none().text_color(rgb(t.dim)).child("›"));
            }
            if enabled {
                row = row.cursor_pointer().on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                    if !*hovered {
                        return;
                    }
                    if let Some(m) = this.menu.as_mut() {
                        if level == 0 {
                            m.focus = Some(i);
                            m.sub_focus = None;
                            m.open_sub = if has_sub { Some(i) } else { None };
                        } else {
                            m.sub_focus = Some(i);
                        }
                        cx.notify();
                    }
                }));
                if has_sub {
                    row = row.on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(m) = this.menu.as_mut() {
                            m.open_sub = Some(i);
                            m.focus = Some(i);
                            cx.notify();
                        }
                    }));
                } else {
                    row = row.on_click(cx.listener(move |this, _, _, cx| this.run_menu_action(action.clone(), cx)));
                }
            }
            if level == 0 && open_sub == Some(i) && has_sub {
                let sub = self.menu_panel(&item.sub, sub_focus, 1, None, None, false, menu_y, scroll_y, cx);
                let sub_h = Self::menu_height(&item.sub).min((self.vh - 16.0).max(120.0));
                let row_y = menu_y + Self::row_top(items, i) - scroll_y;
                let mut sub_top = -6.0;
                if row_y + sub_top + sub_h > self.vh - 8.0 {
                    sub_top = self.vh - 8.0 - sub_h - row_y;
                }
                if row_y + sub_top < 8.0 {
                    sub_top = 8.0 - row_y;
                }
                let sub = if flip {
                    sub.absolute().right(px(MENU_W - 14.)).top(px(sub_top))
                } else {
                    sub.absolute().left(px(MENU_W - 14.)).top(px(sub_top))
                };
                // Deferred so a scrolled parent menu does not clip the submenu.
                row = row.child(deferred(match self.motion(110) {
                    Some(dur) => sub
                        .with_animation(
                            ("sub-fade", i),
                            Animation::new(dur).with_easing(ease_out_quint()),
                            |el, d| el.opacity(d).ml(px(12.0 * (1.0 - d))),
                        )
                        .into_any_element(),
                    None => sub.into_any_element(),
                }).with_priority(12));
            }
            panel = panel.child(row);
        }
        panel
    }

    pub fn render_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (items, pos, focus, open_sub, sub_focus) = {
            let m = self.menu.as_ref()?;
            (m.items.clone(), m.pos, m.focus, m.open_sub, m.sub_focus)
        };
        let vw = f32::from(window.viewport_size().width);
        let vh = f32::from(window.viewport_size().height);
        self.vw = vw;
        self.vh = vh;
        let menu_h = Self::menu_height(&items).min((vh - 16.0).max(120.0));
        let mut x = f32::from(pos.x);
        let mut y = f32::from(pos.y);
        if x + MENU_W > vw - 8.0 {
            x = (vw - MENU_W - 8.0).max(8.0);
        }
        if y + menu_h > vh - 8.0 {
            y = (vh - menu_h - 8.0).max(8.0);
        }
        let flip = x + MENU_W * 2.0 > vw;
        let scroll_y = (-f32::from(self.menu_scroll.offset().y)).max(0.0);
        let panel = self.menu_panel(&items, focus, 0, open_sub, sub_focus, flip, y, scroll_y, cx);
        Some(
            deferred(
                div()
                    .id("menu-backdrop")
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.note_menu_closed();
                            cx.stop_propagation();
                            cx.notify();
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(|this, _, _, cx| {
                            this.note_menu_closed();
                            cx.stop_propagation();
                            cx.notify();
                        }),
                    )
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|_, _, _, cx| {
                            cx.stop_propagation();
                        }),
                    )
                    .child(
                        div()
                            .id("menu-clip")
                            .relative()
                            .absolute()
                            .left(px(x))
                            .top(px(y))
                            .w(px(MENU_W))
                            .h(px(menu_h))
                            .max_h(px(menu_h))
                            .overflow_y_scroll()
                            .track_scroll(&self.menu_scroll)
                            .children(self.menu_scrollbar(menu_h))
                            .occlude()
                            .child(match self.motion(120) {
                                Some(dur) => panel
                                    .with_animation(
                                        "menu-fade",
                                        Animation::new(dur).with_easing(ease_out_quint()),
                                        |el, d| el.opacity(d).mt(px(-12.0 * (1.0 - d))),
                                    )
                                    .into_any_element(),
                                None => panel.into_any_element(),
                            }),
                    ),
            )
            .with_priority(10)
            .into_any_element(),
        )
    }

    // ----- dialogs -----------------------------------------------------------------------------

    fn setting_query(&self) -> String {
        if matches!(self.edit, Some(Edit::SettingsSearch)) {
            self.edit_buf.text.clone()
        } else {
            self.settings_query.clone()
        }
    }

    fn setting_visible(&self, label: &str, hint: &str) -> bool {
        let query = self.setting_query();
        let query = query.trim().to_lowercase();
        query.is_empty() || label.to_lowercase().contains(&query) || hint.to_lowercase().contains(&query)
    }

    fn setting_row(&self, label: &str, hint: &str, control: impl IntoElement) -> Div {
        if !self.setting_visible(label, hint) {
            return div();
        }
        let t = self.theme;
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap_4()
            .mb_2()
            .min_h(px(58.))
            .px_4()
            .py_2()
            .rounded_xl()
            .bg(wash(t.surface, self.cfg.content_alpha()))
            .child(
                div().flex_1().min_w(px(0.)).overflow_hidden().flex().flex_col().gap_0p5().child(label.to_string()).when(!hint.is_empty(), |d| {
                    d.child(div().text_xs().text_color(rgb(t.dim)).child(hint.to_string()))
                }),
            )
            .child(div().flex_none().child(control))
    }

    fn toggle_setting(
        &self,
        cx: &mut Context<Self>,
        id: &'static str,
        label: &'static str,
        hint: &'static str,
        on: bool,
        f: fn(&mut Config),
    ) -> Div {
        if !self.setting_visible(label, hint) {
            return div();
        }
        let t = self.theme;
        let pill = div()
            .id(id)
            .flex()
            .items_center()
            .flex_none()
            .w(px(44.))
            .h(px(26.))
            .px(px(3.))
            .rounded_full()
            .cursor_pointer()
            .bg(rgb(if on { t.accent } else { t.border }))
            .child({
                let knob = div().w(px(20.)).h(px(20.)).rounded_full().bg(rgb(0xffffff));
                if self.cfg.animations {
                    knob.with_spring(
                        (id, 1usize),
                        SpringAnimation::new(SpringConfig::new(420.0, 32.0, 1.0)).to(if on { 1.0f32 } else { 0.0 }),
                        |el, v| el.ml(px(18.0 * v)),
                    )
                    .into_any_element()
                } else {
                    knob.ml(px(if on { 18. } else { 0. })).into_any_element()
                }
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                f(&mut this.cfg);
                this.after_cfg_change(cx);
            }));
        self.setting_row(label, hint, pill)
    }

    fn segment_setting(
        &self,
        cx: &mut Context<Self>,
        id: &'static str,
        label: &'static str,
        hint: &'static str,
        options: &'static [&'static str],
        selected: usize,
        pick: fn(&mut Config, usize),
    ) -> Div {
        let t = self.theme;
        let mut row = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_0p5()
            .p_0p5()
            .rounded_xl()
            .bg(wash(t.hover, 0.95));
        for (i, opt) in options.iter().enumerate() {
            let on = i == selected;
            row = row.child(
                div()
                    .id((id, i))
                    .px_2p5()
                    .h(px(28.))
                    .flex()
                    .items_center()
                    .rounded_lg()
                    .cursor_pointer()
                    .when(on, |d| d.bg(rgb(t.accent)).text_color(rgb(on_accent(t.accent))))
                    .when(!on, |d| d.text_color(rgb(t.dim)).hover(|s| s.bg(wash(t.selected, 0.7)).text_color(rgb(t.text))))
                    .child(*opt)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        pick(&mut this.cfg, i);
                        this.after_cfg_change(cx);
                    })),
            );
        }
        self.setting_row(label, hint, row)
    }

    fn stepper_setting(
        &self,
        cx: &mut Context<Self>,
        ids: (&'static str, &'static str),
        label: &'static str,
        hint: &'static str,
        value_text: String,
        minus: fn(&mut Config),
        plus: fn(&mut Config),
    ) -> Div {
        let t = self.theme;
        let btn = |id: &'static str, text: &'static str| {
            div().id(id).w(px(30.)).h(px(30.)).flex().items_center().justify_center().rounded_lg().cursor_pointer().bg(wash(t.hover, 0.95)).hover(|s| s.bg(rgb(t.selected))).child(text)
        };
        let ctl = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .child(btn(ids.0, "−").on_click(cx.listener(move |this, _, _, cx| {
                minus(&mut this.cfg);
                this.after_cfg_change(cx);
            })))
            .child(div().w(px(64.)).flex().justify_center().child(value_text))
            .child(btn(ids.1, "+").on_click(cx.listener(move |this, _, _, cx| {
                plus(&mut this.cfg);
                this.after_cfg_change(cx);
            })));
        self.setting_row(label, hint, ctl)
    }

    fn properties_card(&mut self, card: Stateful<Div>, cx: &mut Context<Self>) -> Stateful<Div> {
        let t = self.theme;
        let Some(Dialog::Properties { props, total, paths, tab, md5, sha1, sha256, sha512, hash_busy, media, verify, pick_app }) = self.dialog.as_ref() else {
            return card;
        };
        let tab = *tab;
        let pick_app = *pick_app;
        let title = props.title.clone();
        let kind = props.kind.clone();
        let location = props.location.clone();
        let created = props.created.clone();
        let modified = props.modified.clone();
        let accessed = props.accessed.clone();
        let permissions = props.permissions.clone();
        let owner_name = props.owner_name.clone();
        let group_name = props.group_name.clone();
        let mode = props.mode;
        let disk = props.disk;
        let link = props.link_target.clone();
        let count = props.count;
        let paths = paths.clone();
        let total = *total;
        let media = media.clone();
        let md5 = md5.clone();
        let sha1 = sha1.clone();
        let sha256 = sha256.clone();
        let sha512 = sha512.clone();
        let hash_busy = hash_busy.clone();
        let verify = verify.clone();
        let single_file = paths.len() == 1 && paths[0].is_file();
        let path = paths.first().cloned();

        let size = match total {
            Some((bytes, files)) if count != 1 || paths.first().is_some_and(|p| p.is_dir()) => format!(
                "{} ({} byte{}) in {} file{}",
                fsops::format_size(bytes),
                bytes,
                plural(bytes as usize),
                files,
                plural(files as usize)
            ),
            Some((bytes, _)) => format!("{} ({} byte{})", fsops::format_size(bytes), bytes, plural(bytes as usize)),
            None => "Calculating…".into(),
        };

        let mut tabs = div().flex().flex_row().gap_1().flex_none();
        for (i, label) in [(0u8, "General"), (1, "Permissions"), (2, "Details"), (3, "Checksums")] {
            if i == 3 && (!single_file || !self.cfg.menu_checksums) {
                continue;
            }
            let on = tab == i;
            tabs = tabs.child(
                div()
                    .id(("prop-tab", i as usize))
                    .px_3()
                    .h(px(30.))
                    .flex()
                    .items_center()
                    .rounded_lg()
                    .cursor_pointer()
                    .when(on, |d| d.bg(rgb(t.selected)).text_color(rgb(t.text)))
                    .when(!on, |d| d.text_color(rgb(t.dim)).hover(|s| s.bg(rgb(t.hover))))
                    .child(label)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(Dialog::Properties { tab, pick_app, .. }) = &mut this.dialog {
                            *tab = i;
                            *pick_app = false;
                            cx.notify();
                        }
                    })),
            );
        }

        let mut body = div().id("props-body").flex().flex_col().gap_2().flex_1().min_h(px(0.)).overflow_y_scroll().pr_1();
        match tab {
            0 => {
                if let Some(p) = &path {
                    let icon = fsops::icon_for_path(p);
                    body = body.child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_3()
                            .child(match icon {
                                Some(ic) => img(ic).w(px(48.)).h(px(48.)).object_fit(ObjectFit::Contain).into_any_element(),
                                None => div().w(px(48.)).h(px(48.)).into_any_element(),
                            })
                            .child(div().flex_1().text_lg().child(SharedString::from(title.clone()))),
                    );
                }
                body = prop_line(body, t, "Type", kind.clone());
                if single_file {
                    let apps = path.as_ref().map(|p| fsops::apps_for(p)).unwrap_or_default();
                    let current = apps.first().cloned();
                    let mut open = div().flex().flex_row().items_center().gap_2().child(div().w(px(120.)).flex_none().text_color(rgb(t.dim)).child("Open with"));
                    if let Some(app) = &current {
                        if let Some(icon) = app.icon.as_deref().and_then(|n| icon_named(n, 20., t.text)) {
                            open = open.child(icon);
                        }
                        open = open.child(div().flex_1().child(SharedString::from(app.name.clone())));
                    } else {
                        open = open.child(div().flex_1().text_color(rgb(t.dim)).child("No default app"));
                    }
                    open = open.child(
                        dialog_button(t, "prop-change", "Change…", false).on_click(cx.listener(|this, _, _, cx| {
                            if let Some(Dialog::Properties { pick_app, .. }) = &mut this.dialog {
                                *pick_app = !*pick_app;
                                cx.notify();
                            }
                        })),
                    );
                    body = body.child(open);
                    if pick_app {
                        for (i, app) in apps.into_iter().take(10).enumerate() {
                            let app = Arc::new(app);
                            let mut row = div()
                                .id(("prop-app", i))
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap_2()
                                .h(px(30.))
                                .px_2()
                                .rounded_md()
                                .cursor_pointer()
                                .hover(|s| s.bg(rgb(t.hover)));
                            if let Some(icon) = app.icon.as_deref().and_then(|n| icon_named(n, 20., t.text)) {
                                row = row.child(icon);
                            }
                            let path = path.clone();
                            body = body.child(row.child(app.name.clone()).on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(path) = path.clone() {
                                    this.apply_default_app(path, (*app).clone(), cx);
                                    if let Some(Dialog::Properties { pick_app, .. }) = &mut this.dialog {
                                        *pick_app = false;
                                    }
                                }
                            })));
                        }
                    }
                }
                body = prop_line(body, t, "Location", location);
                body = prop_line(body, t, "Size", size.clone());
                if single_file {
                    body = prop_line(body, t, "Size on disk", format!("{} ({} bytes)", fsops::format_size(disk), disk));
                    if !link.is_empty() {
                        body = prop_line(body, t, "Link to", link);
                    }
                    body = prop_line(body, t, "Created", created.clone());
                    body = prop_line(body, t, "Modified", modified.clone());
                    body = prop_line(body, t, "Accessed", accessed.clone());
                    if let Some(p) = &path {
                        body = prop_line(body, t, "Path", p.display().to_string());
                    }
                }
            }
            1 => {
                if count != 1 {
                    body = body.child(div().text_color(rgb(t.dim)).child("Select one item to change permissions."));
                } else {
                    body = body.child(div().text_color(rgb(t.dim)).child(SharedString::from(permissions)));
                    for (who, shift) in [("Owner", 6u32), ("Group", 3), ("Others", 0)] {
                        let mut row = div().flex().flex_row().items_center().gap_2().child(div().w(px(80.)).child(who));
                        for (label, bit) in [("Read", 4u32), ("Write", 2), ("Execute", 1)] {
                            let mask = bit << shift;
                            let on = mode & mask != 0;
                            row = row.child(perm_toggle(t, who, label, on).on_click(cx.listener(move |this, _, _, cx| {
                                let next = if on { mode & !mask } else { mode | mask };
                                this.set_prop_mode(next, cx);
                            })));
                        }
                        body = body.child(row);
                    }
                    body = body.child(div().pt_2().child(format!("User: {owner_name}")));
                    body = body.child(div().child(format!("Group: {group_name}")));
                }
            }
            3 => {
                body = body.child(div().text_color(rgb(t.dim)).child("Paste a checksum to check this file against it."));
                let mut paste_row = div().flex().flex_row().gap_2().items_center();
                let field = if verify.is_empty() { "Checksum".to_string() } else { verify.clone() };
                paste_row = paste_row.child(
                    div()
                        .flex_1()
                        .h(px(34.))
                        .px_2()
                        .flex()
                        .items_center()
                        .rounded_lg()
                        .bg(rgb(t.surface))
                        .border_1()
                        .border_color(rgb(t.border))
                        .child(SharedString::from(field)),
                );
                paste_row = paste_row.child(dialog_button(t, "prop-paste", "Paste", false).on_click(cx.listener(|this, _, _, cx| {
                    if let Some(text) = cx.read_from_clipboard().and_then(|c| c.text()) {
                        if let Some(Dialog::Properties { verify, .. }) = &mut this.dialog {
                            *verify = text;
                            cx.notify();
                        }
                    }
                })));
                body = body.child(paste_row);
                if let Some(msg) = checksum_status(&verify, [&md5, &sha1, &sha256, &sha512]) {
                    let bad = msg.starts_with("Checksums do not");
                    body = body.child(div().text_color(rgb(if bad { 0xe06c75 } else { 0x7dce82 })).child(msg));
                }
                for (label, kind, value) in [
                    ("MD5", "md5", md5),
                    ("SHA-1", "sha1", sha1),
                    ("SHA-256", "sha256", sha256),
                    ("SHA-512", "sha512", sha512),
                ] {
                    body = body.child(hash_row(t, label, kind, value, hash_busy.iter().any(|k| k == kind), cx));
                }
            }
            _ => {
                body = prop_line(body, t, "Type", kind);
                body = prop_line(body, t, "Size", size);
                if count == 1 {
                    body = prop_line(body, t, "Modified", modified);
                    body = prop_line(body, t, "Accessed", accessed);
                    body = prop_line(body, t, "Created", created);
                }
                match media {
                    None if single_file && fsops::has_tool("mediainfo") => {
                        body = prop_line(body, t, "Media", "Reading…".into());
                    }
                    Some(details) if details.rows.is_empty() && details.sections.is_empty() && single_file => {
                        body = body.child(div().pt_2().text_color(rgb(t.dim)).child("No media details for this file."));
                    }
                    Some(details) if details.has_video() => {
                        for (title, rows) in details.sections {
                            body = body.child(div().pt_2().child(SharedString::from(title)));
                            for (k, v) in rows {
                                body = prop_detail(body, t, k, v);
                            }
                        }
                    }
                    Some(details) => {
                        for (k, v) in details.rows {
                            body = prop_line(body, t, detail_label(&k), detail_value(&k, &v));
                        }
                    }
                    _ => {}
                }
            }
        }

        card.child(div().text_lg().child(SharedString::from(format!("Properties for {}", fsops::elide_middle(&title, 42)))))
            .child(tabs)
            .child(body)
            .child(
                div().flex().flex_row().justify_end().child(dialog_button(t, "dlg-close", "Close", false).on_click(cx.listener(|this, _, _, cx| {
                    this.finish_props_resize();
                    this.dialog = None;
                    cx.notify();
                }))),
            )
            .on_mouse_move(cx.listener(|this, ev: &gpui::MouseMoveEvent, _, cx| {
                this.drag_props_resize(f32::from(ev.position.x), f32::from(ev.position.y), cx);
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _, _, cx| {
                this.finish_props_resize();
                cx.notify();
            }))
            .child(
                div()
                    .id("prop-resize")
                    .absolute()
                    .right_0()
                    .bottom_0()
                    .w(px(18.))
                    .h(px(18.))
                    .cursor_pointer()
                    .child(div().absolute().right(px(4.)).bottom(px(4.)).w(px(8.)).h(px(8.)).border_r_2().border_b_2().border_color(rgb(t.dim)))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                            this.props_resize = Some((f32::from(ev.position.x), f32::from(ev.position.y), this.props_w, this.props_h));
                            cx.stop_propagation();
                        }),
                    ),
            )
    }

    fn section_label(&self, text: &'static str) -> Div {
        if !self.setting_query().trim().is_empty() {
            return div();
        }
        div().pt_3().pb_1().text_sm().text_color(rgb(self.theme.dim)).child(text)
    }

    fn indent_setting(&self, row: Div) -> Div {
        row.ml_4()
    }

    fn group_toggle_setting(
        &self,
        cx: &mut Context<Self>,
        id: &'static str,
        expand_id: &'static str,
        label: &'static str,
        hint: &'static str,
        on: bool,
        open: bool,
        f: fn(&mut Config),
        toggle: fn(&mut FilesApp),
    ) -> Div {
        if !self.setting_visible(label, hint) {
            return div();
        }
        let t = self.theme;
        let pill = div()
            .id(id)
            .flex()
            .items_center()
            .flex_none()
            .w(px(44.))
            .h(px(26.))
            .px(px(3.))
            .rounded_full()
            .cursor_pointer()
            .bg(rgb(if on { t.accent } else { t.border }))
            .child({
                let knob = div().w(px(20.)).h(px(20.)).rounded_full().bg(rgb(0xffffff));
                if self.cfg.animations {
                    knob.with_spring(
                        (id, 1usize),
                        SpringAnimation::new(SpringConfig::new(420.0, 32.0, 1.0)).to(if on { 1.0f32 } else { 0.0 }),
                        |el, v| el.ml(px(18.0 * v)),
                    )
                    .into_any_element()
                } else {
                    knob.ml(px(if on { 18. } else { 0. })).into_any_element()
                }
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                f(&mut this.cfg);
                this.after_cfg_change(cx);
            }));
        self.setting_row(
            label,
            hint,
            div().flex().flex_row().items_center().gap_1().child(self.expand_button(cx, expand_id, open, toggle)).child(pill),
        )
    }

    fn status_bar_group(&self, cx: &mut Context<Self>) -> Div {
        let searching = !self.setting_query().trim().is_empty();
        let child_match = self.setting_visible("Status bar item count", "Folders and files in the current location")
            || self.setting_visible("Status bar selection", "Name and size of the selected items")
            || self.setting_visible("Status bar free space", "");
        let parent_match = self.setting_visible("Show status bar", "");
        let mut col = div().flex().flex_col();
        if parent_match || (searching && child_match) {
            col = col.child(self.group_toggle_setting(
                cx,
                "s-sb",
                "s-sb-exp",
                "Show status bar",
                "",
                self.cfg.status_bar,
                self.settings_status_open,
                |c| c.status_bar = !c.status_bar,
                |this| this.settings_status_open = !this.settings_status_open,
            ));
        }
        let show_children = if searching {
            child_match
        } else {
            self.cfg.status_bar && self.settings_status_open
        };
        if show_children {
            col = col
                .child(self.indent_setting(self.toggle_setting(cx, "s-scount", "Status bar item count", "Folders and files in the current location", self.cfg.status_counts, |c| c.status_counts = !c.status_counts)))
                .child(self.indent_setting(self.toggle_setting(cx, "s-ssel", "Status bar selection", "Name and size of the selected items", self.cfg.status_selection, |c| c.status_selection = !c.status_selection)))
                .child(self.indent_setting(self.toggle_setting(cx, "s-sfree", "Status bar free space", "", self.cfg.status_free, |c| c.status_free = !c.status_free)));
        }
        col
    }

    fn transparency_group(&self, cx: &mut Context<Self>) -> Div {
        let searching = !self.setting_query().trim().is_empty();
        let child_match = self.setting_visible("Backdrop", "")
            || self.setting_visible("Window opacity", "Tabs, toolbar, sidebar and status bar")
            || self.setting_visible("Listing opacity", "Kept a little more solid so names stay readable")
            || self.setting_visible("Menu opacity", "Context menus, dialogs and the command palette");
        let parent_match = self.setting_visible("Transparency", "Lets the desktop show through the window. Needs a compositor.");
        let mut col = div().flex().flex_col();
        if parent_match || (searching && child_match) {
            col = col.child(self.group_toggle_setting(
                cx,
                "s-trans",
                "s-trans-exp",
                "Transparency",
                "Lets the desktop show through the window. Needs a compositor.",
                self.cfg.transparency,
                self.settings_transparency_open,
                |c| c.transparency = !c.transparency,
                |this| this.settings_transparency_open = !this.settings_transparency_open,
            ));
        }
        let show_children = if searching {
            child_match
        } else {
            self.cfg.transparency && self.settings_transparency_open
        };
        if show_children {
            col = col
                .child(self.indent_setting(self.segment_setting(cx, "s-back", "Backdrop", "", &["Clear", "Blurred"], if self.cfg.backdrop == Backdrop::Clear { 0 } else { 1 }, |c, i| {
                    c.backdrop = if i == 0 { Backdrop::Clear } else { Backdrop::Blurred }
                })))
                .child(self.indent_setting(self.stepper_setting(cx, ("s-opm", "s-opp"), "Window opacity", "Tabs, toolbar, sidebar and status bar", format!("{}%", self.cfg.opacity), |c| c.opacity = step_opacity(c.opacity, -1, OPACITY_MIN), |c| c.opacity = step_opacity(c.opacity, 1, OPACITY_MIN))))
                .child(self.indent_setting(self.stepper_setting(cx, ("s-com", "s-cop"), "Listing opacity", "Kept a little more solid so names stay readable", format!("{}%", self.cfg.content_opacity), |c| c.content_opacity = step_opacity(c.content_opacity, -1, CONTENT_OPACITY_MIN), |c| c.content_opacity = step_opacity(c.content_opacity, 1, CONTENT_OPACITY_MIN))))
                .child(self.indent_setting(self.stepper_setting(cx, ("s-mem", "s-mep"), "Menu opacity", "Context menus, dialogs and the command palette", format!("{}%", self.cfg.menu_opacity), |c| c.menu_opacity = step_opacity(c.menu_opacity, -1, MENU_OPACITY_MIN), |c| c.menu_opacity = step_opacity(c.menu_opacity, 1, MENU_OPACITY_MIN))));
        }
        col
    }

    fn reset_confirm_overlay(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let kind = self.confirm_reset?;
        let t = self.theme;
        let (title, body) = match kind {
            ResetAsk::Settings => ("Reset all settings?", "This restores every setting and shortcut to the defaults. Pins and saved network places stay."),
            ResetAsk::Shortcuts => ("Reset all shortcuts?", "Every shortcut goes back to its default keys."),
        };
        Some(
            deferred(
                div()
                    .id("reset-confirm")
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(rgba(0x00000099))
                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.cancel_reset(cx)))
                    .child(
                        div()
                            .id("reset-confirm-card")
                            .w(px(420.))
                            .p_4()
                            .flex()
                            .flex_col()
                            .gap_3()
                            .rounded_xl()
                            .bg(wash(t.menu, self.cfg.menu_alpha()))
                            .border_1()
                            .border_color(rgb(t.border))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .child(div().text_lg().child(title))
                            .child(div().text_color(rgb(t.dim)).child(body))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .justify_end()
                                    .gap_2()
                                    .child(dialog_button(t, "reset-cancel", "Cancel", false).on_click(cx.listener(|this, _, _, cx| this.cancel_reset(cx))))
                                    .child(dialog_button(t, "reset-ok", "Reset", true).on_click(cx.listener(|this, _, _, cx| this.confirm_reset_now(cx)))),
                            ),
                    ),
            )
            .into_any_element(),
        )
    }

    fn expand_button(&self, cx: &mut Context<Self>, id: &'static str, open: bool, toggle: fn(&mut FilesApp)) -> Stateful<Div> {
        let t = self.theme;
        div()
            .id(id)
            .w(px(28.))
            .h(px(28.))
            .flex()
            .items_center()
            .justify_center()
            .rounded_md()
            .cursor_pointer()
            .text_color(rgb(t.dim))
            .hover(|s| s.bg(wash(t.hover, 0.95)))
            .child(if open { "▾" } else { "▸" })
            .on_click(cx.listener(move |this, _, _, cx| {
                toggle(this);
                cx.notify();
            }))
    }

    fn action_setting(&self, cx: &mut Context<Self>, id: &'static str, label: &'static str, hint: &'static str, button: &'static str, click: fn(&mut FilesApp, &mut Context<FilesApp>)) -> Div {
        let t = self.theme;
        let btn = div()
            .id(id)
            .px_3()
            .h(px(28.))
            .flex()
            .items_center()
            .rounded_lg()
            .cursor_pointer()
            .bg(wash(t.hover, 0.95))
            .hover(|s| s.bg(rgb(t.selected)))
            .child(button)
            .on_click(cx.listener(move |this, _, _, cx| click(this, cx)));
        self.setting_row(label, hint, btn)
    }

    fn preset_setting(&self, cx: &mut Context<Self>) -> Div {
        let t = self.theme;
        let btn = |id: &'static str, label: &'static str, power: bool| {
            div()
                .id(id)
                .px_3()
                .h(px(28.))
                .flex()
                .items_center()
                .rounded_lg()
                .cursor_pointer()
                .bg(wash(t.hover, 0.95))
                .hover(|s| s.bg(rgb(t.selected)))
                .child(label)
                .on_click(cx.listener(move |this, _, _, cx| this.apply_menu_preset(power, cx)))
        };
        self.setting_row(
            "Context menu preset",
            "Simple keeps everyday actions. Power user turns on the extra tools.",
            div().flex().flex_row().gap_2().child(btn("s-preset-simple", "Simple", false)).child(btn("s-preset-power", "Power user", true)),
        )
    }

    fn tool_setting(&self, cx: &mut Context<Self>, id: &'static str, label: &'static str, hint: &'static str, current: &str, terminal: bool) -> Div {
        let t = self.theme;
        let shown = if current.is_empty() { "Automatic".to_string() } else { current.to_string() };
        let btn = div()
            .id(id)
            .px_3()
            .h(px(28.))
            .flex()
            .items_center()
            .rounded_md()
            .cursor_pointer()
            .bg(rgb(t.hover))
            .hover(|s| s.bg(rgb(t.selected)))
            .child(shown)
            .on_click(cx.listener(move |this, _, _, cx| {
                let mut opts = vec![String::new()];
                let cands: &[&str] = if terminal {
                    &["konsole", "gnome-terminal", "kitty", "alacritty", "wezterm", "foot", "xterm", "xdg-terminal-exec"]
                } else {
                    &["kate", "kwrite", "code", "codium", "gedit", "xed", "mousepad"]
                };
                for c in cands {
                    if fsops::has_tool(c) {
                        opts.push((*c).to_string());
                    }
                }
                let cur = if terminal { this.cfg.preferred_terminal.clone() } else { this.cfg.preferred_editor.clone() };
                let ix = opts.iter().position(|o| o == &cur).unwrap_or(0);
                let next = opts[(ix + 1) % opts.len()].clone();
                if terminal {
                    this.cfg.preferred_terminal = next;
                } else {
                    this.cfg.preferred_editor = next;
                }
                this.after_cfg_change(cx);
            }));
        self.setting_row(label, hint, btn)
    }

    fn settings_nav(&self, cx: &mut Context<Self>, page: u8, label: &'static str, icon: &'static str) -> Stateful<Div> {
        let t = self.theme;
        let on = self.settings_page == page;
        div()
            .id(("set-nav", page as usize))
            .h(px(40.))
            .px_3()
            .gap_2()
            .flex()
            .flex_row()
            .items_center()
            .rounded_lg()
            .cursor_pointer()
            .when(on, |d| d.bg(wash(t.selected, 0.95)).text_color(rgb(t.text)))
            .when(!on, |d| d.text_color(rgb(t.dim)).hover(|s| s.bg(wash(t.hover, 0.9)).text_color(rgb(t.text))))
            .child(icon_named_or(icon, 18., if on { t.text } else { t.dim }))
            .child(label)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.settings_page = page;
                this.settings_query.clear();
                if matches!(this.edit, Some(Edit::SettingsSearch)) {
                    this.edit = None;
                }
                cx.notify();
            }))
    }

    fn settings_page_name(page: u8) -> &'static str {
        match page {
            1 => "Layout",
            2 => "Behaviour",
            3 => "Appearance",
            4 => "Context menu",
            5 => "Integrations",
            6 => "Shortcuts",
            _ => "Browsing",
        }
    }

    pub fn render_dialog(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if matches!(self.dialog.as_ref(), Some(Dialog::Settings)) {
            return None;
        }
        let t = self.theme;
        self.dialog_btn_draw.set(0);
        DLG_FOCUS.with(|c| c.set((0, self.dialog_btn)));
        let properties = matches!(self.dialog.as_ref(), Some(Dialog::Properties { .. }));
        let card = div()
            .id("dialog-card")
            .flex()
            .flex_col()
            .gap_3()
            .w(relative(0.42))
            .when(!properties, |d| d.w(px(540.)).max_w(relative(0.92)))
            .when(properties, |d| {
                d.relative()
                    .w(px(self.props_w))
                    .h(px(self.props_h))
                    .max_w(px((self.vw - 24.0).max(420.0)))
                    .max_h(px((self.vh - 24.0).max(360.0)))
                    .p_4()
            })
            .when(!properties, |d| d.max_h(relative(0.94)).p_5())
            .overflow_hidden()
            .rounded_xl()
            .bg(wash(t.menu, self.cfg.menu_alpha()))
            .border_1()
            .border_color(wash(t.border, 0.9))
            .shadow_lg()
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());

        if matches!(self.dialog.as_ref(), Some(Dialog::Properties { .. })) {
            let card = self.properties_card(card, cx);
            return Some(self.dialog_shell(card, cx));
        }

        let card = match self.dialog.as_ref()? {
            Dialog::Properties { .. } => card,
            Dialog::BulkRename { paths, pattern } => {
                let n = paths.len();
                let preview: Vec<String> = paths
                    .iter()
                    .take(6)
                    .enumerate()
                    .map(|(i, p)| {
                        let old = p.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                        format!("{old}  →  {}", fsops::expand_rename(pattern, p, i + 1))
                    })
                    .collect();
                let editing = matches!(self.edit, Some(Edit::BulkPattern));
                let mut c = card
                    .child(div().text_lg().child(format!("Rename {n} items")))
                    .child(div().text_color(rgb(t.dim)).child("Use {name}, {stem}, {ext}, {date}, {n} or {n:02}."))
                    .child(
                        div()
                            .id("bulk-pattern")
                            .mt_2()
                            .px_2()
                            .h(px(32.))
                            .flex()
                            .items_center()
                            .rounded_md()
                            .border_1()
                            .border_color(rgb(t.accent))
                            .bg(rgb(t.surface))
                            .cursor_text()
                            .child(if editing {
                                text_field(&self.edit_buf, &t, self.edit_scroll, cx).into_any_element()
                            } else {
                                div().child(pattern.clone()).into_any_element()
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                if matches!(this.edit, Some(Edit::BulkPattern)) {
                                    return;
                                }
                                let p = match &this.dialog {
                                    Some(Dialog::BulkRename { pattern, .. }) => pattern.clone(),
                                    _ => "{name}".into(),
                                };
                                this.start_edit(Edit::BulkPattern, p, cx);
                            })),
                    );
                for line in preview {
                    c = c.child(div().text_sm().truncate().child(SharedString::from(line)));
                }
                c.child(
                    div()
                        .flex()
                        .flex_row()
                        .justify_end()
                        .gap_2()
                        .child(dialog_button(t, "bulk-cancel", "Cancel", false).on_click(cx.listener(|this, _, _, cx| {
                            this.dialog = None;
                            this.edit = None;
                            cx.notify();
                        })))
                        .child(dialog_button(t, "bulk-ok", "Rename", true).on_click(cx.listener(|this, _, _, cx| {
                            this.apply_bulk_rename(cx);
                        }))),
                )
            }
            Dialog::ConfirmDelete(paths) => {
                let paths = paths.clone();
                let subject = crate::app::named_items(&paths);
                card.child(div().text_lg().child("Delete permanently?"))
                    .child(div().text_color(rgb(t.dim)).child(format!(
                        "{subject} will be deleted for good. This can't be undone."
                    )))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .justify_end()
                            .gap_2()
                            .child(dialog_button(t, "dlg-cancel", "Cancel", false).on_click(cx.listener(|this, _, _, cx| {
                                this.dialog = None;
                                cx.notify();
                            })))
                            .child(dialog_button(t, "dlg-delete", "Delete", true).on_click(cx.listener(
                                move |this, _, _, cx| this.delete_permanent(paths.clone(), cx),
                            ))),
                    )
            }
            Dialog::ConfirmQuitTransfer => {
                card.child(div().text_lg().child("A transfer is still running"))
                    .child(div().text_color(rgb(t.dim)).child("Quitting now can leave a partial copy or move."))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .justify_end()
                            .gap_2()
                            .child(dialog_button(t, "dlg-stay-transfer", "Cancel", false).on_click(cx.listener(|this, _, _, cx| {
                                this.dialog = None;
                                cx.notify();
                            })))
                            .child(dialog_button(t, "dlg-quit-transfer", "Quit", true).on_click(cx.listener(|this, _, window, cx| {
                                this.cancel_transfers();
                                this.allow_close = true;
                                this.dialog = None;
                                this.flush_save();
                                window.remove_window();
                                cx.notify();
                            }))),
                    )
            }
            Dialog::ConfirmClose => {
                card.child(div().text_lg().child("Close this window?"))
                    .child(div().text_color(rgb(t.dim)).child("Several tabs are still open."))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .justify_end()
                            .gap_2()
                            .child(dialog_button(t, "dlg-stay", "Cancel", false).on_click(cx.listener(|this, _, _, cx| {
                                this.dialog = None;
                                cx.notify();
                            })))
                            .child(dialog_button(t, "dlg-close-win", "Close", true).on_click(cx.listener(|this, _, window, cx| {
                                this.allow_close = true;
                                this.dialog = None;
                                this.flush_save();
                                window.remove_window();
                                cx.notify();
                            }))),
                    )
            }
            Dialog::PickDefaultApp { path, apps } => {
                let path = path.clone();
                let mime = fsops::mime_for(&path);
                let mut list = div().id("pick-default-apps").flex().flex_col().gap_1().max_h(px(320.)).overflow_y_scroll();
                for (i, app) in apps.iter().cloned().enumerate() {
                    let path = path.clone();
                    let mut row = div()
                        .id(("def-app", i))
                        .h(px(36.))
                        .px_2()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .rounded_md()
                        .cursor_pointer()
                        .hover(|s| s.bg(rgb(t.hover)));
                    if let Some(icon) = app.icon.as_deref().and_then(|n| icon_named(n, 22., t.text)) {
                        row = row.child(icon);
                    }
                    list = list.child(row.child(app.name.clone()).on_click(cx.listener(move |this, _, _, cx| {
                        this.apply_default_app(path.clone(), app.clone(), cx);
                        this.dialog = None;
                        cx.notify();
                    })));
                }
                card.child(div().text_lg().child("Set as default app"))
                    .child(div().text_sm().text_color(rgb(t.dim)).child(format!("Always open {mime} files with")))
                    .child(list)
                    .child(
                        div().flex().flex_row().justify_end().child(
                            dialog_button(t, "def-cancel", "Cancel", false).on_click(cx.listener(|this, _, _, cx| {
                                this.dialog = None;
                                cx.notify();
                            })),
                        ),
                    )
            }
            Dialog::PickFolder { title, dest, folders, extract, cut, .. } => {
                let title = title.clone();
                let dest_label = dest.display().to_string();
                let folders = folders.clone();
                let action_label = if *extract { "Extract here" } else if *cut { "Move here" } else { "Copy here" };
                let mut list = div().id("pick-folders").flex().flex_col().gap_1().max_h(px(280.)).overflow_y_scroll();
                for (i, (name, path)) in folders.into_iter().enumerate() {
                    let path = path.clone();
                    list = list.child(
                        div()
                            .id(("pick", i))
                            .h(px(30.))
                            .px_2()
                            .flex()
                            .items_center()
                            .rounded_md()
                            .cursor_pointer()
                            .hover(|s| s.bg(rgb(t.hover)))
                            .child(name)
                            .on_click(cx.listener(move |this, _, _, cx| this.pick_folder_enter(path.clone(), cx))),
                    );
                }
                card.child(div().text_lg().child(title))
                    .child(div().text_sm().text_color(rgb(t.dim)).truncate().child(dest_label))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap_2()
                            .child(dialog_button(t, "pick-up", "Up", false).on_click(cx.listener(|this, _, _, cx| this.pick_folder_up(cx)))),
                    )
                    .child(list)
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .justify_end()
                            .gap_2()
                            .child(dialog_button(t, "pick-cancel", "Cancel", false).on_click(cx.listener(|this, _, _, cx| {
                                this.dialog = None;
                                cx.notify();
                            })))
                            .child(dialog_button(t, "pick-ok", action_label, false).on_click(cx.listener(|this, _, _, cx| this.pick_folder_confirm(cx)))),
                    )
            }
            Dialog::ConfirmTrash(paths) => {
                let paths = paths.clone();
                let subject = crate::app::named_items(&paths);
                card.child(div().text_lg().child("Move to Trash?"))
                    .child(div().text_color(rgb(t.dim)).child(format!("Move {subject} to the Trash?")))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .justify_end()
                            .gap_2()
                            .child(dialog_button(t, "dlg-cancel2", "Cancel", false).on_click(cx.listener(|this, _, _, cx| {
                                this.dialog = None;
                                cx.notify();
                            })))
                            .child(dialog_button(t, "dlg-trash", "Move to Trash", false).on_click(cx.listener(
                                move |this, _, _, cx| this.trash_paths(paths.clone(), cx),
                            ))),
                    )
            }
            Dialog::JournalRecover { path, summary } => {
                let path = path.clone();
                let summary = summary.clone();
                card.child(div().text_lg().child("A transfer was interrupted"))
                    .child(div().text_color(rgb(t.dim)).child(summary))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .justify_end()
                            .gap_2()
                            .child(dialog_button(t, "jr-dismiss", "Dismiss", false).on_click(cx.listener(move |this, _, _, cx| {
                                crate::journal::discard(&path);
                                this.dialog = None;
                                cx.notify();
                            })))
                            .child(dialog_button(t, "jr-back", "Roll back", true).on_click(cx.listener(|this, _, _, cx| this.rollback_journal(cx))))
                            .child(dialog_button(t, "jr-resume", "Resume", false).on_click(cx.listener(|this, _, _, cx| this.resume_journal(cx)))),
                    )
            }
            Dialog::UpdateArchive { .. } => {
                card.child(div().text_lg().child("Update the archive?"))
                    .child(div().text_color(rgb(t.dim)).child("The opened file changed. Write those edits back into the archive."))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .justify_end()
                            .gap_2()
                            .child(dialog_button(t, "ar-no", "Not now", false).on_click(cx.listener(|this, _, _, cx| {
                                if let Some(Dialog::UpdateArchive { cache, .. }) = this.dialog.as_ref() {
                                    let cache = cache.clone();
                                    if let Some(open) = this.archive_opens.iter_mut().find(|open| open.2 == cache) {
                                        if let Ok(modified) = std::fs::metadata(&cache).and_then(|meta| meta.modified()) {
                                            open.3 = modified;
                                        }
                                    }
                                }
                                this.dialog = None;
                                cx.notify();
                            })))
                            .child(dialog_button(t, "ar-yes", "Update", false).on_click(cx.listener(|this, _, _, cx| this.update_archive(cx)))),
                    )
            }
            Dialog::RestoreTo { dest, folders, .. } => {
                let dest_name = dest.display().to_string();
                let folders = folders.clone();
                card.child(div().text_lg().child("Restore to"))
                    .child(div().text_color(rgb(t.dim)).child(dest_name))
                    .child(
                        div().id("restore-to-folders").flex().flex_col().gap_1().max_h(px(240.)).overflow_y_scroll().children(folders.into_iter().enumerate().map(|(i, (name, path))| {
                            let path2 = path.clone();
                            div()
                                .id(("restore-folder", i))
                                .px_2()
                                .py_1()
                                .rounded_md()
                                .cursor_pointer()
                                .hover(|s| s.bg(rgb(t.hover)))
                                .child(name)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if let Some(Dialog::RestoreTo { dest, folders, .. }) = &mut this.dialog {
                                        *dest = path2.clone();
                                        *folders = fsops::list_subfolders(dest);
                                    }
                                    cx.notify();
                                }))
                        })),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .justify_end()
                            .gap_2()
                            .child(dialog_button(t, "rt-cancel", "Cancel", false).on_click(cx.listener(|this, _, _, cx| {
                                this.dialog = None;
                                cx.notify();
                            })))
                            .child(dialog_button(t, "rt-ok", "Restore", false).on_click(cx.listener(|this, _, _, cx| this.confirm_restore_to(cx)))),
                    )
            }
            Dialog::MergeReview { items, dest, cut, rows } => {
                let cut = *cut;
                let shown = rows.iter().take(12).cloned().collect::<Vec<_>>();
                let extra = rows.len().saturating_sub(shown.len());
                let btn = |id: &'static str, label: &'static str, danger: bool, policy: Conflict, cx: &mut Context<Self>| {
                    let (i, d) = (items.clone(), dest.clone());
                    dialog_button(t, id, label, danger).on_click(cx.listener(move |this, _, _, cx| {
                        this.start_transfer(i.clone(), d.clone(), cut, policy, cx)
                    }))
                };
                let mut list = div().id("merge-review").flex().flex_col().gap_1().max_h(px(260.)).overflow_y_scroll();
                for row in shown {
                    list = list.child(
                        div()
                            .flex()
                            .flex_row()
                            .gap_2()
                            .text_xs()
                            .child(div().w(px(72.)).child(row.kind))
                            .child(div().flex_1().truncate().child(row.name))
                            .child(div().w(px(140.)).child(format!("{} {}", row.src_size, row.src_date)))
                            .child(div().w(px(140.)).child(format!("{} {}", row.dst_size, row.dst_date))),
                    );
                }
                if extra > 0 {
                    list = list.child(div().text_xs().text_color(rgb(t.dim)).child(format!("{extra} more")));
                }
                card.w(px(720.))
                    .child(div().text_lg().child("Review before merging"))
                    .child(div().text_color(rgb(t.dim)).text_xs().child("New, replaced and identical files, with size and date."))
                    .child(list)
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .justify_end()
                            .gap_2()
                            .flex_wrap()
                            .child(dialog_button(t, "mr-cancel", "Cancel", false).on_click(cx.listener(|this, _, _, cx| {
                                this.dialog = None;
                                cx.notify();
                            })))
                            .child(btn("mr-skip", "Skip", false, Conflict::Skip, cx))
                            .child(btn("mr-both", "Keep both", false, Conflict::KeepBoth, cx))
                            .child(btn("mr-newer", "Replace if newer", false, Conflict::Newer, cx))
                            .child(btn("mr-replace", "Replace", true, Conflict::Replace, cx)),
                    )
            }
            Dialog::Info { title, rows, body } => {
                let mut c = card
                    .w(px(640.))
                    .max_h(relative(0.86))
                    .child(div().text_lg().child(SharedString::from(title.clone())));
                for (k, v) in rows {
                    c = c.child(
                        div()
                            .flex()
                            .flex_row()
                            .gap_3()
                            .child(div().w(px(110.)).flex_none().text_color(rgb(t.dim)).child(k.clone()))
                            .child(div().flex_1().overflow_hidden().truncate().child(SharedString::from(v.clone()))),
                    );
                }
                if !body.is_empty() {
                    c = c.child(
                        div()
                            .id("info-body")
                            .max_h(px(360.))
                            .overflow_y_scroll()
                            .p_3()
                            .rounded_lg()
                            .bg(wash(t.surface, self.cfg.menu_alpha()))
                            .text_xs()
                            .child(SharedString::from(body.clone())),
                    );
                }
                c.child(div().flex().flex_row().justify_end().gap_2().child(
                    dialog_button(t, "dlg-copy-info", "Copy", false).on_click(cx.listener(|this, _, _, cx| {
                        if let Some(Dialog::Info { body, rows, .. }) = &this.dialog {
                            let mut text = rows.iter().map(|(k, v)| format!("{k}: {v}")).collect::<Vec<_>>().join("\n");
                            if !body.is_empty() {
                                if !text.is_empty() {
                                    text.push_str("\n\n");
                                }
                                text.push_str(body);
                            }
                            cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
                            this.say("Copied");
                        }
                        cx.notify();
                    })),
                ).child(
                    dialog_button(t, "dlg-close-info", "Close", false).on_click(cx.listener(|this, _, _, cx| {
                        this.dialog = None;
                        cx.notify();
                    })),
                ))
            }
            Dialog::Tags => {
                let editing = matches!(self.edit, Some(Edit::TagName));
                let draft = if editing { self.edit_buf.text.clone() } else { String::new() };
                let mut c = card
                    .child(div().text_lg().child("Tags"))
                    .child(div().text_color(rgb(t.dim)).child("Custom tags are stored with the colour presets and written to the same Dolphin tag field."))
                    .child(
                        div()
                            .id("tag-name")
                            .mt_2()
                            .px_2()
                            .h(px(32.))
                            .flex()
                            .items_center()
                            .rounded_md()
                            .border_1()
                            .border_color(rgb(t.accent))
                            .bg(rgb(t.surface))
                            .cursor_text()
                            .child(if editing {
                                text_field(&self.edit_buf, &t, self.edit_scroll, cx).into_any_element()
                            } else if draft.is_empty() {
                                div().text_color(rgb(t.dim)).child("New tag name").into_any_element()
                            } else {
                                div().child(draft).into_any_element()
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                if matches!(this.edit, Some(Edit::TagName)) {
                                    return;
                                }
                                this.start_edit(Edit::TagName, String::new(), cx);
                            })),
                    );
                for (i, name) in this_custom_tags(self).into_iter().enumerate() {
                    let remove = name.clone();
                    c = c.child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .child(div().w(px(10.)).h(px(10.)).rounded_full().bg(rgb(fsops::tag_color(&name))))
                            .child(div().flex_1().child(SharedString::from(name)))
                            .child(
                                div()
                                    .id(("tag-del", i))
                                    .px_2()
                                    .rounded_sm()
                                    .cursor_pointer()
                                    .text_color(rgb(t.dim))
                                    .hover(|s| s.bg(rgb(t.hover)))
                                    .child("Remove")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.remove_custom_tag(&remove, cx);
                                    })),
                            ),
                    );
                }
                c.child(
                    div()
                        .flex()
                        .flex_row()
                        .justify_end()
                        .gap_2()
                        .child(dialog_button(t, "tag-close", "Close", false).on_click(cx.listener(|this, _, _, cx| {
                            this.dialog = None;
                            this.edit = None;
                            cx.notify();
                        })))
                        .child(dialog_button(t, "tag-add", "Add", false).on_click(cx.listener(|this, _, _, cx| {
                            let name = this.edit_buf.text.clone();
                            this.add_custom_tag(&name, cx);
                        }))),
                )
            }
            Dialog::DiskUsage { path, rows } => {
                let title = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.display().to_string());
                let mut c = card
                    .w(px(560.))
                    .child(div().text_lg().child(SharedString::from(format!("Disk usage of {title}"))));
                match rows {
                    None => {
                        c = c.child(div().text_color(rgb(t.dim)).child("Calculating…"));
                    }
                    Some(rows) if rows.is_empty() => {
                        c = c.child(div().text_color(rgb(t.dim)).child("This folder is empty."));
                    }
                    Some(rows) => {
                        let total: u64 = rows.iter().map(|(_, size)| *size).sum();
                        let max = rows.first().map(|(_, size)| *size).unwrap_or(1).max(1);
                        c = c.child(div().text_color(rgb(t.dim)).child(format!("{} in {} item{}", fsops::format_size(total), rows.len(), plural(rows.len()))));
                        let mut list = div().id("usage-list").flex().flex_col().gap_2().max_h(px(420.)).overflow_y_scroll();
                        for (name, size) in rows.iter().take(40) {
                            let frac = (*size as f32 / max as f32).clamp(0.02, 1.0);
                            list = list.child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .gap_2()
                                            .child(div().flex_1().truncate().child(SharedString::from(name.clone())))
                                            .child(div().text_color(rgb(t.dim)).child(fsops::format_size(*size))),
                                    )
                                    .child(
                                        div().h(px(4.)).rounded_full().bg(rgb(t.border)).child(
                                            div().h_full().rounded_full().bg(rgb(t.accent)).w(relative(frac)),
                                        ),
                                    ),
                            );
                        }
                        c = c.child(list);
                    }
                }
                c.child(div().flex().flex_row().justify_end().child(
                    dialog_button(t, "usage-close", "Close", false).on_click(cx.listener(|this, _, _, cx| {
                        this.dialog = None;
                        cx.notify();
                    })),
                ))
            }
            Dialog::SelectPattern { pattern } => {
                let editing = matches!(self.edit, Some(Edit::SelectPattern));
                card.w(px(420.))
                    .child(div().text_lg().child("Select by Name"))
                    .child(div().text_color(rgb(t.dim)).child("Use * and ? as wildcards, or type part of a name."))
                    .child(
                        div()
                            .id("select-pattern")
                            .mt_2()
                            .px_2()
                            .h(px(32.))
                            .flex()
                            .items_center()
                            .rounded_md()
                            .border_1()
                            .border_color(rgb(t.accent))
                            .bg(rgb(t.surface))
                            .cursor_text()
                            .child(if editing {
                                text_field(&self.edit_buf, &t, self.edit_scroll, cx).into_any_element()
                            } else {
                                div().child(pattern.clone()).into_any_element()
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                if matches!(this.edit, Some(Edit::SelectPattern)) {
                                    return;
                                }
                                let p = match &this.dialog {
                                    Some(Dialog::SelectPattern { pattern }) => pattern.clone(),
                                    _ => "*.".into(),
                                };
                                this.start_edit(Edit::SelectPattern, p, cx);
                            })),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .justify_end()
                            .gap_2()
                            .child(dialog_button(t, "select-cancel", "Cancel", false).on_click(cx.listener(|this, _, _, cx| {
                                this.dialog = None;
                                this.edit = None;
                                cx.notify();
                            })))
                            .child(dialog_button(t, "select-ok", "Select", true).on_click(cx.listener(|this, _, _, cx| {
                                if matches!(this.edit, Some(Edit::SelectPattern)) {
                                    if let Some(Dialog::SelectPattern { pattern }) = &mut this.dialog {
                                        *pattern = this.edit_buf.text.trim().to_string();
                                    }
                                }
                                this.apply_select_pattern(cx);
                            }))),
                    )
            }
            Dialog::Settings => card,
        };

        let count = DLG_FOCUS.with(|c| c.get().0);
        self.dialog_btn_count.set(count);
        if self.dialog_btn == usize::MAX && count > 0 {
            self.dialog_btn = count - 1;
        }
        Some(self.dialog_shell(card, cx))
    }

    fn settings_search_box(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        let editing = matches!(self.edit, Some(Edit::SettingsSearch));
        let query = self.setting_query();
        div()
            .id("settings-search")
            .h(px(36.))
            .px_3()
            .flex()
            .items_center()
            .rounded_lg()
            .bg(wash(t.surface, self.cfg.content_alpha()))
            .border_1()
            .border_color(rgb(if editing { t.accent } else { t.border }))
            .cursor_text()
            .on_click(cx.listener(|this, _, _, cx| {
                let text = this.setting_query();
                this.start_edit(Edit::SettingsSearch, text, cx);
            }))
            .child(if editing {
                text_field(&self.edit_buf, &t, self.edit_scroll, cx).into_any_element()
            } else if query.is_empty() {
                div().text_color(rgb(t.dim)).child("Search settings").into_any_element()
            } else {
                div().child(query).into_any_element()
            })
    }

    fn menu_scrollbar(&self, view_h: f32) -> Option<AnyElement> {
        let t = self.theme;
        let max = f32::from(self.menu_scroll.max_offset().y);
        if max <= 1.0 || view_h <= 0.0 {
            return None;
        }
        let off = (-f32::from(self.menu_scroll.offset().y)).clamp(0.0, max);
        let thumb_h = (view_h * view_h / (view_h + max)).max(28.0);
        let top = off / max * (view_h - thumb_h).max(1.0);
        Some(
            div()
                .absolute()
                .top(px(top))
                .right(px(3.))
                .w(px(6.))
                .h(px(thumb_h))
                .rounded_full()
                .bg(rgb(mix(t.text, t.menu, 0.45)))
                .into_any_element(),
        )
    }

    fn settings_scrollbar(&self) -> Option<AnyElement> {
        let t = self.theme;
        let view_h = f32::from(self.settings_scroll.bounds().size.height);
        let max = f32::from(self.settings_scroll.max_offset().y);
        if max <= 1.0 || view_h <= 0.0 {
            return None;
        }
        let off = (-f32::from(self.settings_scroll.offset().y)).clamp(0.0, max);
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
                        .absolute()
                        .top(px(top))
                        .right(px(2.))
                        .w(px(7.))
                        .h(px(thumb_h))
                        .rounded_full()
                        .bg(rgb(mix(t.text, t.surface, 0.55))),
                )
                .into_any_element(),
        )
    }

    pub fn render_settings_page(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let cfg = &self.cfg;
        let page = self.settings_page;
        let searching = !self.setting_query().trim().is_empty();
        let pages: Vec<u8> = if searching { (0..=6).collect() } else { vec![page] };
        let mut sections: Vec<Div> = Vec::new();
        for page in pages {
        let page_rows: Vec<Div> = match page {
                    1 => vec![
                        self.section_label("Layout"),
                        self.toggle_setting(cx, "s-sync", "Use the same layout in every folder", "Off: each folder remembers its own view, sorting and grouping.", cfg.sync_views, |c| c.sync_views = !c.sync_views),
                        self.segment_setting(cx, "s-group", "Group by", cfg.group_by.label(), &["None", "Name", "Date", "Type", "Size"], match cfg.group_by {
                            GroupBy::None => 0,
                            GroupBy::Name => 1,
                            GroupBy::Modified => 2,
                            GroupBy::Kind => 3,
                            GroupBy::Size => 4,
                        }, |c, i| {
                            c.group_by = match i {
                                1 => GroupBy::Name,
                                2 => GroupBy::Modified,
                                3 => GroupBy::Kind,
                                4 => GroupBy::Size,
                                _ => GroupBy::None,
                            }
                        }),
                        self.stepper_setting(cx, ("s-gm", "s-gp"), "Icon size", "Icons and Cards layouts", format!("{} px", cfg.grid_icon), |c| c.grid_icon = step_size(&GRID_SIZES, c.grid_icon, -1), |c| c.grid_icon = step_size(&GRID_SIZES, c.grid_icon, 1)),
                        self.stepper_setting(cx, ("s-lm", "s-lp"), "List icon size", "Details and List layouts", format!("{} px", cfg.list_icon), |c| c.list_icon = step_size(&LIST_SIZES, c.list_icon, -1), |c| c.list_icon = step_size(&LIST_SIZES, c.list_icon, 1)),
                        self.segment_setting(cx, "s-dens", "Density", "How tightly rows sit together", &["Compact", "Comfortable", "Spacious"], match cfg.density {
                            Density::Compact => 0,
                            Density::Comfortable => 1,
                            Density::Spacious => 2,
                        }, |c, i| {
                            c.density = match i {
                                0 => Density::Compact,
                                2 => Density::Spacious,
                                _ => Density::Comfortable,
                            }
                        }),
                        self.toggle_setting(cx, "s-chk", "Show selection checkboxes", "Tick several files without holding Ctrl", cfg.checkboxes, |c| c.checkboxes = !c.checkboxes),
                        self.status_bar_group(cx),
                        self.toggle_setting(cx, "s-cmd", "Show command bar", "New, Cut, Copy, Sort and View. The keyboard and the right-click menu stay available when this is off. Ctrl+, still opens Settings.", cfg.show_command_bar, |c| c.show_command_bar = !c.show_command_bar),
                        self.toggle_setting(cx, "s-hidetab", "Hide the tab strip for one tab", "The strip comes back when a second tab is open. Ctrl+T still opens a tab.", cfg.hide_single_tab, |c| c.hide_single_tab = !c.hide_single_tab),
                        self.segment_setting(cx, "s-addr", "Address bar", "Breadcrumbs, or the full path as one line", &["Breadcrumbs", "Full path"], if cfg.address_breadcrumbs { 0 } else { 1 }, |c, i| c.address_breadcrumbs = i == 0),
                        self.stepper_setting(cx, ("s-sbm", "s-sbp"), "Sidebar width", "Places and Devices", format!("{} px", cfg.sidebar_width), |c| c.sidebar_width = step_sidebar(c.sidebar_width, -1), |c| c.sidebar_width = step_sidebar(c.sidebar_width, 1)),
                        self.toggle_setting(cx, "s-gsz", "Show sizes in the icon grid", "File size under each name. Folders use folder sizes or item counts when those are on.", cfg.grid_sizes, |c| c.grid_sizes = !c.grid_sizes),
                        self.toggle_setting(cx, "s-fp", "Show folders panel", "A folder tree next to Places (F7)", cfg.folders_panel, |c| c.folders_panel = !c.folders_panel),
                        self.toggle_setting(cx, "s-spl", "Show Places", "Pinned folders under Computer", cfg.show_places, |c| c.show_places = !c.show_places),
                        self.toggle_setting(cx, "s-sdev", "Show Devices", "Drives, phones and removable media", cfg.show_devices, |c| c.show_devices = !c.show_devices),
                        self.toggle_setting(cx, "s-strash", "Show Trash", "", cfg.show_trash, |c| c.show_trash = !c.show_trash),
                    ],
                    2 => vec![
                        self.section_label("Behaviour"),
                        self.toggle_setting(cx, "s-cd", "Ask before deleting permanently", "", cfg.confirm_delete, |c| c.confirm_delete = !c.confirm_delete),
                        self.toggle_setting(cx, "s-ct", "Ask before moving to Trash", "", cfg.confirm_trash, |c| c.confirm_trash = !c.confirm_trash),
                        self.toggle_setting(cx, "s-cclose", "Ask before closing several tabs", "Confirm when the window still has more than one tab", cfg.confirm_close_tabs, |c| c.confirm_close_tabs = !c.confirm_close_tabs),
                        self.toggle_setting(cx, "s-crepl", "Ask before replacing a file", "Copy and move offer Replace, Keep both, Replace if newer and Skip. Off: the existing file stays and the new copy is renamed.", cfg.confirm_replace, |c| c.confirm_replace = !c.confirm_replace),
                        self.toggle_setting(cx, "s-verify", "Verify after copy", "Hash the source and the copy. Useful for large files on external drives.", cfg.verify_copy, |c| c.verify_copy = !c.verify_copy),
                        self.toggle_setting(cx, "s-rwin", "Remember window size", "Reopen kfiles at the last size and position", cfg.remember_window, |c| c.remember_window = !c.remember_window),
                        self.toggle_setting(cx, "s-session", "Restore session", "Reopen the same tabs, split and folders next time. Overrides Open at startup. Off until you turn it on.", cfg.restore_session, |c| c.restore_session = !c.restore_session),
                        self.segment_setting(cx, "s-start", "Open at startup", "Used when session restore is off. Computer is the start page.", &["Computer", "Personal", "Last folder"], match cfg.startup {
                            Startup::Home => 0,
                            Startup::Personal => 1,
                            Startup::Last => 2,
                        }, |c, i| {
                            c.startup = match i {
                                1 => Startup::Personal,
                                2 => Startup::Last,
                                _ => Startup::Home,
                            };
                        }),
                        self.toggle_setting(cx, "s-fsz", "Show folder sizes", "Calculated in the background. Can be slow on large trees.", cfg.folder_sizes, |c| c.folder_sizes = !c.folder_sizes),
                        self.toggle_setting(cx, "s-arch", "Browse archives like folders", "Off: archives open in the default app instead", cfg.browse_archives, |c| c.browse_archives = !c.browse_archives),
                        self.section_label("Settings file"),
                        self.action_setting(cx, "s-export", "Export settings", "Save settings and shortcuts to a file", "Export…", |this, cx| this.export_settings(cx)),
                        self.action_setting(cx, "s-import", "Import settings", "Replace settings and shortcuts from a file", "Import…", |this, cx| this.import_settings(cx)),
                    ],
                    3 => vec![
                        self.section_label("Appearance"),
                        self.segment_setting(cx, "s-theme", "Colour theme", "System follows your KDE colours.", &["System", "Dark", "Light"], match cfg.theme {
                            ThemeMode::System => 0,
                            ThemeMode::Dark => 1,
                            ThemeMode::Light => 2,
                        }, |c, i| {
                            c.theme = match i {
                                1 => ThemeMode::Dark,
                                2 => ThemeMode::Light,
                                _ => ThemeMode::System,
                            }
                        }),
                        self.segment_setting(cx, "s-anim", "Animations", "Menus, dialogs, folder changes, progress and speed", &["Off", "Slow", "Normal", "Fast"], if !cfg.animations {
                            0
                        } else {
                            match cfg.anim_speed {
                                AnimSpeed::Slow => 1,
                                AnimSpeed::Normal => 2,
                                AnimSpeed::Fast => 3,
                            }
                        }, |c, i| {
                            if i == 0 {
                                c.animations = false;
                            } else {
                                c.animations = true;
                                c.anim_speed = match i {
                                    1 => AnimSpeed::Slow,
                                    3 => AnimSpeed::Fast,
                                    _ => AnimSpeed::Normal,
                                };
                            }
                        }),
                        self.transparency_group(cx),
                        self.stepper_setting(cx, ("s-txm", "s-txp"), "Interface text size", "Separate from icon size", format!("{} px", cfg.ui_text), |c| c.ui_text = step_ui_text(c.ui_text, -1), |c| c.ui_text = step_ui_text(c.ui_text, 1)),
                    ],
                    4 => vec![
                        self.section_label("Context menu"),
                        self.preset_setting(cx),
                        self.section_label("Files"),
                        self.toggle_setting(cx, "s-mow", "Open With", "Installed apps that can open the selected file", cfg.menu_open_with, |c| c.menu_open_with = !c.menu_open_with),
                        self.toggle_setting(cx, "s-mdup", "Duplicate", "", cfg.menu_duplicate, |c| c.menu_duplicate = !c.menu_duplicate),
                        self.toggle_setting(cx, "s-mname", "Copy file name", "", cfg.menu_copy_name, |c| c.menu_copy_name = !c.menu_copy_name),
                        self.toggle_setting(cx, "s-mpath", "Copy path", "", cfg.menu_copy_path, |c| c.menu_copy_path = !c.menu_copy_path),
                        self.toggle_setting(cx, "s-mterm", "Open terminal here", "On folders and the folder background", cfg.menu_terminal, |c| c.menu_terminal = !c.menu_terminal),
                        self.toggle_setting(cx, "s-medit", "Open in text editor", "Kate, KWrite, VS Code or another editor found on this PC", cfg.menu_editor, |c| c.menu_editor = !c.menu_editor),
                        self.toggle_setting(cx, "s-mrun", "Run", "AppImages, desktop files, scripts and executables. Off until you turn it on.", cfg.menu_run, |c| c.menu_run = !c.menu_run),
                        self.toggle_setting(cx, "s-mdel", "Delete permanently", "Menu, Shift+Delete, and the command palette", cfg.menu_delete, |c| c.menu_delete = !c.menu_delete),
                        self.section_label("Archives"),
                        self.toggle_setting(cx, "s-mzip", "Compress and extract", "", cfg.menu_compress, |c| c.menu_compress = !c.menu_compress),
                        self.toggle_setting(cx, "s-mmount", "Mount ISO", "Mount disc images from the right-click menu. Off until you turn it on.", cfg.menu_mount, |c| c.menu_mount = !c.menu_mount),
                        self.section_label("Media"),
                        self.toggle_setting(cx, "s-mmed", "Media apps", "MediaInfo, VLC, mpv and extract audio when those programs are installed", cfg.menu_media, |c| c.menu_media = !c.menu_media),
                        self.toggle_setting(cx, "s-mimg", "Image actions", "Rotate, wallpaper and Gwenview when it is installed", cfg.menu_image, |c| c.menu_image = !c.menu_image),
                        self.toggle_setting(cx, "s-mshare", "Send to phone", "Uses KDE Connect when it is installed", cfg.menu_share, |c| c.menu_share = !c.menu_share),
                        self.toggle_setting(cx, "s-memail", "Send by Email", "Opens the desktop mail composer. Off until you turn it on.", cfg.menu_email, |c| c.menu_email = !c.menu_email),
                        self.section_label("Advanced"),
                        self.toggle_setting(cx, "s-mhash", "Checksums", "Copy checksums from the menu and show them in Properties", cfg.menu_checksums, |c| c.menu_checksums = !c.menu_checksums),
                        self.toggle_setting(cx, "s-mhex", "Hex dump", "Inspect the first bytes of a file", cfg.menu_hex, |c| c.menu_hex = !c.menu_hex),
                        self.toggle_setting(cx, "s-muri", "Copy as URI", "Copy file:/// paths. Off until you turn it on.", cfg.menu_copy_uri, |c| c.menu_copy_uri = !c.menu_copy_uri),
                        self.toggle_setting(cx, "s-mexec", "Make Executable", "Adds the execute bit. Off until you turn it on.", cfg.menu_exec, |c| c.menu_exec = !c.menu_exec),
                    ],
                    5 => vec![
                        self.section_label("Integrations"),
                        self.toggle_setting(cx, "s-net", "Network places", "Show Connect to server and saved shares in the sidebar. Off until you turn it on.", cfg.show_network, |c| c.show_network = !c.show_network),
                        self.toggle_setting(cx, "s-defm", "Use as default file manager", "Open folders from other apps with kfiles. Off until you turn it on.", cfg.default_file_manager, |c| c.default_file_manager = !c.default_file_manager),
                        self.toggle_setting(cx, "s-git", "Show Git status", "Branch and changed files in the status bar and Details layout", cfg.git_status, |c| c.git_status = !c.git_status),
                        self.tool_setting(cx, "s-term", "Default terminal", "Used by Open Terminal Here", &cfg.preferred_terminal, true),
                        self.tool_setting(cx, "s-edit", "Default text editor", "Used by Open in text editor", &cfg.preferred_editor, false),
                    ],
                    6 => {
                        let mut rows = vec![self.section_label("Keyboard shortcuts")];
                        rows.push(self.setting_row(
                            "Click a shortcut, then press the new keys",
                            if self.shortcut_edit.is_some() { "Press the new shortcut. Escape cancels." } else { "A shortcut already used by another command is refused. Custom actions go in ~/.config/kfiles/servicemenus" },
                            div()
                                .id("shortcut-reset-all")
                                .px_2()
                                .py_1()
                                .rounded_md()
                                .cursor_pointer()
                                .bg(rgb(t.hover))
                                .child("Reset all")
                                .on_click(cx.listener(|this, _, _, cx| this.ask_reset_all_shortcuts(cx))),
                        ));
                        for (i, def) in crate::shortcuts::DEFAULTS.iter().enumerate() {
                            let id = def.id.to_string();
                            let reset_id = def.id.to_string();
                            let keys = crate::shortcuts::keys_for(&self.cfg.shortcuts, def.id);
                            let conflict = crate::shortcuts::conflict_for(&self.cfg.shortcuts, def.id, &keys);
                            let custom = self.cfg.shortcuts.contains_key(def.id);
                            let label = if self.shortcut_edit.as_deref() == Some(def.id) {
                                "Press keys…".to_string()
                            } else {
                                crate::shortcuts::display_for(&self.cfg.shortcuts, def.id)
                            };
                            let hint = if let Some(other) = conflict {
                                format!("Conflicts with {other}")
                            } else if custom {
                                format!("Default {}", def.display)
                            } else {
                                String::new()
                            };
                            rows.push(self.setting_row(
                                def.label,
                                &hint,
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .id(("shortcut", i))
                                            .px_2()
                                            .py_1()
                                            .rounded_md()
                                            .cursor_pointer()
                                            .bg(rgb(t.hover))
                                            .child(label)
                                            .on_click(cx.listener(move |this, _, _, cx| this.capture_shortcut(id.clone(), cx))),
                                    )
                                    .when(custom, |d| {
                                        d.child(
                                            div()
                                                .id(("shortcut-reset", i))
                                                .px_2()
                                                .py_1()
                                                .rounded_md()
                                                .cursor_pointer()
                                                .text_color(rgb(t.dim))
                                                .child("Reset")
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.cfg.shortcuts.remove(&reset_id);
                                                    this.cfg.save();
                                                    crate::bind_app_keys(cx, &this.cfg);
                                                    cx.notify();
                                                })),
                                        )
                                    }),
                            ));
                        }
                        rows
                    }
                    _ => vec![
                        self.section_label("Browsing"),
                        self.segment_setting(cx, "s-click", "Open items with", "", &["Single click", "Double click"], if cfg.single_click { 0 } else { 1 }, |c, i| c.single_click = i == 0),
                        self.toggle_setting(cx, "s-thumbs", "Show thumbnails", "Images, video and PDF files", cfg.thumbnails, |c| c.thumbnails = !c.thumbnails),
                        self.toggle_setting(cx, "s-fprev", "Show folder previews", "Pictures from inside a folder, drawn on the folder icon", cfg.folder_previews, |c| c.folder_previews = !c.folder_previews),
                        self.toggle_setting(cx, "s-fcount", "Show item count in folders", "Details layout. Counted in the background.", cfg.folder_counts, |c| c.folder_counts = !c.folder_counts),
                        self.toggle_setting(cx, "s-dblup", "Double-click empty space to go up", "", cfg.dblclick_up, |c| c.dblclick_up = !c.dblclick_up),
                        self.toggle_setting(cx, "s-midtab", "Middle-click a folder to open a new tab", "", cfg.middle_click_tab, |c| c.middle_click_tab = !c.middle_click_tab),
                        self.segment_setting(cx, "s-srch", "Search starts in", "", &["This folder", "Everywhere"], if cfg.search_everywhere_default { 1 } else { 0 }, |c, i| c.search_everywhere_default = i == 1),
                        self.toggle_setting(cx, "s-hidden", "Show hidden files", "", cfg.show_hidden, |c| c.show_hidden = !c.show_hidden),
                        self.toggle_setting(cx, "s-ff", "Sort folders before files", "", cfg.folders_first, |c| c.folders_first = !c.folders_first),
                        self.toggle_setting(cx, "s-ext", "Show file extensions", "Turn off to hide .jpg, .pdf and similar suffixes", cfg.show_extensions, |c| c.show_extensions = !c.show_extensions),
                        self.toggle_setting(cx, "s-rel", "Use relative dates", "Just now, 3 h ago, Yesterday", cfg.relative_dates, |c| c.relative_dates = !c.relative_dates),
                        self.toggle_setting(cx, "s-quick", "Show quick access on Computer", "Pinned folders on the start page. Off by default so Computer stays focused on drives.", cfg.show_quick, |c| c.show_quick = !c.show_quick),
                        self.toggle_setting(cx, "s-rec", "Show recent files on Computer", "", cfg.show_recent, |c| c.show_recent = !c.show_recent),
                        self.toggle_setting(cx, "s-tags", "Show tags", "Colour tags in the sidebar, Computer, menus and file rows. Off unless you use them.", cfg.tags, |c| c.tags = !c.tags),
                    ],
                };
        sections.extend(page_rows);
        }
        let mut list = div()
            .id("settings-list")
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .track_scroll(&self.settings_scroll)
            .flex_1()
            .min_h(px(0.))
            .min_w(px(0.))
            .w_full()
            .pr_3();
        // gap is on the rows so hidden search rows do not leave holes
        for s in sections {
            list = list.child(s);
        }
        let settings_bar = self.settings_scrollbar();
        let nav = div()
            .id("settings-nav")
            .flex()
            .flex_col()
            .gap_1()
            .w(px(220.))
            .flex_none()
            .p_3()
            .overflow_y_scroll()
            .bg(wash(t.sidebar, self.cfg.chrome_alpha()))
            .border_r_1()
            .border_color(wash(t.border, 0.9))
            .child(div().px_2().pt_1().pb_2().text_xl().child("Settings"))
            .child(self.settings_nav(cx, 0, "Browsing", "folder"))
            .child(self.settings_nav(cx, 1, "Layout", "view-list-details"))
            .child(self.settings_nav(cx, 2, "Behaviour", "preferences-system"))
            .child(self.settings_nav(cx, 3, "Appearance", "kfiles-appearance"))
            .child(self.settings_nav(cx, 4, "Context menu", "configure"))
            .child(self.settings_nav(cx, 5, "Integrations", "network-server"))
            .child(self.settings_nav(cx, 6, "Shortcuts", "input-keyboard"));
        let title = Self::settings_page_name(page);
        let confirm = self.reset_confirm_overlay(cx);
        div()
            .id("settings-page")
            .relative()
            .flex()
            .flex_row()
            .flex_1()
            .h_full()
            .min_h(px(0.))
            .min_w(px(0.))
            .overflow_hidden()
            .bg(wash(t.bg, self.cfg.content_alpha()))
            .child(nav)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w(px(0.))
                    .overflow_hidden()
                    .px_6()
                    .pt_5()
                    .pb_4()
                    .gap_3()
                    .child(div().text_2xl().child(if searching { "Search" } else { title }))
                    .child(self.settings_search_box(cx))
                    .child(
                        div()
                            .relative()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_h(px(0.))
                            .child(list)
                            .children(settings_bar),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .pt_1()
                            .child(dialog_button(t, "dlg-reset-page", "Reset page", false).on_click(cx.listener(|this, _, _, cx| this.reset_settings_page(cx))))
                            .child(dialog_button(t, "dlg-reset-all", "Reset all", false).on_click(cx.listener(|this, _, _, cx| this.ask_reset_all_settings(cx))))
                            .child(div().flex_1().text_xs().text_color(rgb(t.dim)).child("Changes save as you go"))
                            .child(dialog_button(t, "dlg-done", "Done", false).on_click(cx.listener(|this, _, _, cx| {
                                this.confirm_reset = None;
                                this.dialog = None;
                                cx.notify();
                            }))),
                    ),
            )
            .children(confirm)
            .into_any_element()
    }

    fn dialog_shell(&mut self, card: Stateful<Div>, cx: &mut Context<Self>) -> AnyElement {
        deferred(
            div()
                .id("dialog-backdrop")
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .bg(rgba(0x00000099))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.dialog = None;
                        this.props_resize = None;
                        cx.notify();
                    }),
                )
                .on_mouse_move(cx.listener(|this, ev: &gpui::MouseMoveEvent, _, cx| {
                    this.drag_props_resize(f32::from(ev.position.x), f32::from(ev.position.y), cx);
                }))
                .on_mouse_up(MouseButton::Left, cx.listener(|this, _, _, cx| {
                    if this.props_resize.take().is_some() {
                        cx.notify();
                    }
                }))
                .child(match self.motion(170) {
                    Some(dur) => card
                        .with_animation(
                            "dlg-card-anim",
                            Animation::new(dur).with_easing(ease_out_quint()),
                            |el, d| el.mt(px(32.0 * (1.0 - d))).opacity(d),
                        )
                        .into_any_element(),
                    None => card.into_any_element(),
                }),
        )
        .with_priority(20)
        .into_any_element()
    }
}

fn this_custom_tags(app: &FilesApp) -> Vec<String> {
    app.cfg.custom_tags.clone()
}

fn prop_line(body: Stateful<Div>, t: Theme, label: impl Into<SharedString>, value: String) -> Stateful<Div> {
    prop_pair(body, t, label, value, 120.)
}

/// Full MediaInfo labels are longer than the short Details names.
fn prop_detail(body: Stateful<Div>, t: Theme, label: impl Into<SharedString>, value: String) -> Stateful<Div> {
    prop_pair(body, t, label, value, 250.)
}

fn prop_pair(body: Stateful<Div>, t: Theme, label: impl Into<SharedString>, value: String, label_w: f32) -> Stateful<Div> {
    body.child(
        div()
            .flex()
            .flex_row()
            .gap_3()
            .child(div().w(px(label_w)).flex_none().text_color(rgb(t.dim)).child(label.into()))
            .child(div().flex_1().min_w(px(0.)).child(SharedString::from(value))),
    )
}

fn perm_toggle(t: Theme, who: &'static str, label: &'static str, on: bool) -> Stateful<Div> {
    div()
        .id(SharedString::from(format!("perm-{who}-{label}")))
        .px_2()
        .h(px(28.))
        .flex()
        .items_center()
        .rounded_md()
        .cursor_pointer()
        .bg(rgb(if on { t.selected } else { t.hover }))
        .child(format!("{} {label}", if on { "✓" } else { "" }))
}

fn hash_row(t: Theme, label: &'static str, kind: &'static str, value: Option<String>, busy: bool, cx: &mut Context<FilesApp>) -> Div {
    let mut row = div().flex().flex_row().items_center().gap_2().child(div().w(px(72.)).flex_none().text_color(rgb(t.dim)).child(label));
    match value {
        Some(hash) => {
            let copy = hash.clone();
            row = row.child(div().flex_1().text_xs().child(SharedString::from(hash))).child(
                dialog_button(t, kind, "Copy", false).on_click(cx.listener(move |this, _, _, cx| {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(copy.clone()));
                    this.say(format!("Copied {label}"));
                    cx.notify();
                })),
            );
        }
        None if busy => {
            row = row.child(div().flex_1().text_color(rgb(t.dim)).child("Calculating…"));
        }
        None => {
            row = row.child(div().flex_1()).child(dialog_button(t, kind, "Calculate", false).on_click(cx.listener(move |this, _, _, cx| {
                this.calc_prop_hash(kind, cx);
            })));
        }
    }
    row
}

fn checksum_status(verify: &str, hashes: [&Option<String>; 4]) -> Option<String> {
    let want = verify.chars().filter(|c| c.is_ascii_hexdigit()).collect::<String>().to_ascii_lowercase();
    if want.is_empty() {
        return None;
    }
    let known: Vec<String> = hashes.into_iter().flatten().map(|h| h.to_ascii_lowercase()).collect();
    if known.iter().any(|h| h == &want) {
        Some("Checksums match.".into())
    } else if known.iter().any(|h| h.len() == want.len()) {
        Some("Checksums do not match.".into())
    } else if known.is_empty() {
        Some("Calculate a checksum to compare.".into())
    } else {
        Some("Calculate the matching checksum type to compare.".into())
    }
}

fn detail_label(key: &str) -> String {
    let (base, n) = key.rsplit_once(' ').filter(|(_, n)| n.chars().all(|c| c.is_ascii_digit())).map(|(b, n)| (b, Some(n))).unwrap_or((key, None));
    let label = match base {
        "Resolution" => "Dimensions",
        "Overall bit rate" => "Bitrate",
        "Video codec" => "Video Codec",
        "Audio codec" => "Audio Codec",
        "Frame rate" => "Frame Rate",
        "Aspect ratio" => "Aspect Ratio",
        "Color space" => "Color Space",
        "Pixel format" => "Pixel Format",
        "Sample rate" => "Sample Rate",
        "Bit depth" => "Bit Depth",
        "Image format" => "Image Format",
        other => other,
    };
    match n {
        Some(n) => format!("{label} {n}"),
        None => label.to_string(),
    }
}

fn detail_value(key: &str, value: &str) -> String {
    if key.starts_with("Resolution") {
        let parts: Vec<String> = value.split('×').map(|p| comma_num(p.trim())).collect();
        if parts.len() == 2 {
            return format!("{} × {}", parts[0], parts[1]);
        }
    }
    value.to_string()
}

fn comma_num(s: &str) -> String {
    let digits: String = s.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return s.to_string();
    }
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn dialog_button(t: Theme, id: &'static str, label: &'static str, danger: bool) -> Stateful<Div> {
    let (ix, focus) = DLG_FOCUS.with(|c| c.get());
    DLG_FOCUS.with(|c| c.set((ix + 1, focus)));
    let focused = focus == ix;
    div()
        .id(id)
        .px_4()
        .h(px(34.))
        .flex()
        .items_center()
        .rounded_lg()
        .cursor_pointer()
        .border_2()
        .border_color(rgb(if focused { t.accent } else if danger { 0xc42b1c } else { t.hover }))
        .bg(rgb(if danger { 0xc42b1c } else { t.hover }))
        .hover(|s| s.bg(rgb(if danger { 0xa52317 } else { t.selected })))
        .text_color(rgb(if danger { 0xffffff } else { t.text }))
        .child(label)
}
