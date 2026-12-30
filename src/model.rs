//! Data model: panes, tabs, menus, dialogs, drag payload and persisted settings.

use std::{collections::{BTreeSet, HashMap}, fs, path::{Path, PathBuf}, sync::Arc};

use gpui::{
    Context, IntoElement, Pixels, Point, Render, SharedString, UniformListScrollHandle, Window, div, prelude::*, px,
    rgb,
};

use crate::fsops::{self, AppInfo, Entry, OpProgress, Props, SortKey};
use crate::theme::{Theme, ThemeMode};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum TypeFilter {
    #[default]
    All,
    Folders,
    Images,
    Videos,
}

impl TypeFilter {
    pub fn matches(self, e: &Entry) -> bool {
        match self {
            TypeFilter::All => true,
            TypeFilter::Folders => e.is_dir,
            TypeFilter::Images => e.is_image,
            TypeFilter::Videos => !e.is_dir && fsops::is_video(&e.path),
        }
    }

    pub fn label(self) -> Option<&'static str> {
        match self {
            TypeFilter::All => None,
            TypeFilter::Folders => Some("Folders"),
            TypeFilter::Images => Some("Images"),
            TypeFilter::Videos => Some("Videos"),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ViewMode {
    Details,
    Grid,
    Columns,
    List,
    Cards,
    Adaptive,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Startup {
    Home,
    Personal,
    Last,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Density {
    Compact,
    Comfortable,
    Spacious,
}

impl Density {
    pub fn row_extra(self) -> f32 {
        match self {
            Density::Compact => 6.0,
            Density::Comfortable => 10.0,
            Density::Spacious => 16.0,
        }
    }

    pub fn min_row(self) -> f32 {
        match self {
            Density::Compact => 24.0,
            Density::Comfortable => 28.0,
            Density::Spacious => 36.0,
        }
    }

    /// Left and right inset of a listing pane.
    pub fn tile_inset(self) -> f32 {
        match self {
            Density::Compact => 8.0,
            Density::Comfortable => 12.0,
            Density::Spacious => 16.0,
        }
    }

    /// Gap between neighbouring tiles, and between rows.
    pub fn tile_gap(self) -> f32 {
        match self {
            Density::Compact => 6.0,
            Density::Comfortable => 8.0,
            Density::Spacious => 12.0,
        }
    }

    /// Inner padding of a grid or card tile.
    pub fn tile_pad(self) -> f32 {
        match self {
            Density::Compact => 6.0,
            Density::Comfortable => 10.0,
            Density::Spacious => 14.0,
        }
    }

    /// Space between a grid icon and its label.
    pub fn grid_icon_gap(self) -> f32 {
        match self {
            Density::Compact => 4.0,
            Density::Comfortable => 6.0,
            Density::Spacious => 8.0,
        }
    }

    /// Two-line name block under a grid icon.
    pub fn grid_label_h(self) -> f32 {
        match self {
            Density::Compact => 28.0,
            Density::Comfortable => 32.0,
            Density::Spacious => 36.0,
        }
    }
}

/// Overlay scrollbar reserve so the last column is not clipped.
pub const LISTING_SCROLLBAR: f32 = 12.0;

/// Trash Original Location needs more room than Type, including the header.
pub fn kind_column_width(col_kind: u32, in_trash: bool) -> u32 {
    if in_trash { col_kind.max(220) } else { col_kind }
}

/// Icon-grid cell size. `sizes` adds a line under the name for the file size.
pub fn grid_dims_for(icon: u32, density: Density, sizes: bool) -> (f32, f32) {
    let i = icon as f32;
    let pad = density.tile_pad();
    let w = (i + pad * 2.0 + 36.0).max(108.0);
    let size_h = if sizes { 16.0 } else { 0.0 };
    let h = pad + i + density.grid_icon_gap() + density.grid_label_h() + size_h + pad + density.tile_gap();
    (w, h)
}

pub fn list_dims(icon: u32, density: Density) -> (f32, f32) {
    let i = icon as f32;
    (220.0, (i + density.row_extra() + 4.0).max(density.min_row() + 4.0))
}

pub fn cards_dims(icon: u32, density: Density) -> (f32, f32) {
    let i = icon.max(48) as f32;
    let pad = density.tile_pad();
    let w = (i + pad * 2.0 + 72.0).max(176.0);
    let h = pad + i + density.grid_icon_gap() + 18.0 + 16.0 + pad + density.tile_gap();
    (w, h)
}

pub fn tile_cols(avail: f32, cell_w: f32, density: Density) -> usize {
    let inset = density.tile_inset();
    let gap = density.tile_gap();
    let inner = (avail - inset * 2.0 - LISTING_SCROLLBAR).max(cell_w);
    (((inner + gap) / (cell_w + gap)).floor() as usize).max(1)
}

/// How the compositor treats the pixels behind the window.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Backdrop {
    /// See-through, no blur.
    Clear,
    /// See-through, with the desktop behind the window blurred (KWin and other compositors that support it).
    Blurred,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum AnimSpeed {
    Slow,
    Normal,
    Fast,
}

impl AnimSpeed {
    /// Scales a base duration. Slow stretches it, Fast shortens it.
    pub fn scale(self, ms: u64) -> u64 {
        let scaled = match self {
            AnimSpeed::Slow => ms * 8 / 5,
            AnimSpeed::Normal => ms,
            AnimSpeed::Fast => ms * 3 / 5,
        };
        scaled.max(40)
    }

    pub fn label(self) -> &'static str {
        match self {
            AnimSpeed::Slow => "Slow",
            AnimSpeed::Normal => "Normal",
            AnimSpeed::Fast => "Fast",
        }
    }

    #[allow(dead_code)]
    pub fn next(self) -> Self {
        match self {
            AnimSpeed::Slow => AnimSpeed::Normal,
            AnimSpeed::Normal => AnimSpeed::Fast,
            AnimSpeed::Fast => AnimSpeed::Slow,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum GroupBy {
    None,
    Name,
    Modified,
    Kind,
    Size,
}

impl GroupBy {
    pub fn label(self) -> &'static str {
        match self {
            GroupBy::None => "None",
            GroupBy::Name => "Name",
            GroupBy::Modified => "Date modified",
            GroupBy::Kind => "Type",
            GroupBy::Size => "Size",
        }
    }

    #[allow(dead_code)]
    pub fn next(self) -> Self {
        match self {
            GroupBy::None => GroupBy::Name,
            GroupBy::Name => GroupBy::Modified,
            GroupBy::Modified => GroupBy::Kind,
            GroupBy::Kind => GroupBy::Size,
            GroupBy::Size => GroupBy::None,
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            GroupBy::None => "none",
            GroupBy::Name => "name",
            GroupBy::Modified => "modified",
            GroupBy::Kind => "kind",
            GroupBy::Size => "size",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "name" => GroupBy::Name,
            "modified" => GroupBy::Modified,
            "kind" => GroupBy::Kind,
            "size" => GroupBy::Size,
            _ => GroupBy::None,
        }
    }
}

#[derive(Clone, Copy)]
pub struct ViewOpts {
    pub show_hidden: bool,
    pub sort_key: SortKey,
    pub sort_asc: bool,
    pub folders_first: bool,
    pub hidden_last: bool,
    pub show_tags: bool,
    pub group_by: GroupBy,
}

#[derive(Clone)]
pub enum VisualRow {
    Header(SharedString),
    Items(Vec<usize>),
}

#[derive(Clone, Copy)]
pub struct FolderView {
    pub view: ViewMode,
    pub sort_key: SortKey,
    pub sort_asc: bool,
    pub group_by: GroupBy,
}

pub struct SearchInfo {
    pub label: SharedString,
    pub running: bool,
    pub kind: fsops::SearchKind,
}

#[derive(Clone, PartialEq, Eq)]
pub struct NavLoc {
    pub path: PathBuf,
    /// Folder inside `path` when browsing an archive. `None` means a normal filesystem location.
    pub inner: Option<PathBuf>,
}

impl NavLoc {
    pub fn fs(path: PathBuf) -> Self {
        Self { path, inner: None }
    }
}

pub struct Pane {
    pub path: PathBuf,
    /// When set, `path` is an archive and this is the folder being shown inside it.
    pub archive_inner: Option<PathBuf>,
    pub back: Vec<NavLoc>,
    pub forward: Vec<NavLoc>,
    /// The full, sorted folder listing.
    pub all: Vec<Entry>,
    /// What is shown: `all` narrowed by `filter`, or search results.
    pub entries: Vec<Entry>,
    pub filter: String,
    /// Narrows the current folder to folders, images, or videos.
    pub type_filter: TypeFilter,
    /// Selected files, keyed by path so a refresh or filter cannot point at a different row.
    pub selected: BTreeSet<PathBuf>,
    pub anchor: Option<PathBuf>,
    pub cursor: Option<PathBuf>,
    pub scroll: UniformListScrollHandle,
    pub error: Option<SharedString>,
    pub search: Option<SearchInfo>,
    /// Visual rows for the current layout, including group headers.
    pub visual: Vec<VisualRow>,
    /// Columns used to build `visual`, so keyboard jumps scroll to the right row.
    pub list_cols: usize,
}

impl Pane {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            archive_inner: None,
            back: Vec::new(),
            forward: Vec::new(),
            all: Vec::new(),
            entries: Vec::new(),
            filter: String::new(),
            type_filter: TypeFilter::All,
            selected: BTreeSet::new(),
            anchor: None,
            cursor: None,
            scroll: UniformListScrollHandle::new(),
            error: None,
            search: None,
            visual: Vec::new(),
            list_cols: 1,
        }
    }

    pub fn in_trash(&self) -> bool {
        self.path.starts_with(fsops::trash_files_dir())
    }

    pub fn in_archive(&self) -> bool {
        self.archive_inner.is_some()
    }

    pub fn loc(&self) -> NavLoc {
        NavLoc { path: self.path.clone(), inner: self.archive_inner.clone() }
    }

    pub fn display_path(&self) -> PathBuf {
        match &self.archive_inner {
            Some(inner) if !inner.as_os_str().is_empty() => self.path.join(inner),
            _ => self.path.clone(),
        }
    }

    pub fn reload(&mut self, o: &ViewOpts) {
        // Search results are not a folder listing. Refresh, paste, trash, and the
        // watcher all reload panes, and clearing search here dropped the user out
        // of an in-progress search. Callers that leave search clear it first.
        if self.search.is_some() {
            return;
        }
        if fsops::is_home_page(&self.path) {
            self.all.clear();
            self.entries.clear();
            self.clear_selection();
            self.cursor = None;
            self.error = None;
            return;
        }
        if let Some(inner) = self.archive_inner.clone() {
            match fsops::list_archive(&self.path, &inner, o.show_hidden) {
                Ok(mut entries) => {
                    fsops::sort(&mut entries, o.sort_key, o.sort_asc, o.folders_first, o.hidden_last);
                    self.all = entries;
                    self.error = None;
                }
                Err(err) => {
                    self.all.clear();
                    self.error = Some(format!("Can't open this archive: {err}").into());
                }
            }
            self.rebuild(o);
            self.prune_missing_selection();
            return;
        }
        let listed = if self.in_trash() {
            Ok(fsops::list_trash())
        } else {
            fsops::read_dir(&self.path, o.show_hidden, o.show_tags)
        };
        match listed {
            Ok(mut entries) => {
                fsops::sort(&mut entries, o.sort_key, o.sort_asc, o.folders_first, o.hidden_last);
                if self.in_trash() {
                    fsops::annotate_trash(&mut entries);
                    if o.sort_key == fsops::SortKey::Kind {
                        entries.sort_by(|a, b| a.origin.cmp(&b.origin).then_with(|| a.lname.cmp(&b.lname)));
                        if !o.sort_asc {
                            entries.reverse();
                        }
                    }
                }
                self.all = entries;
                self.error = None;
            }
            Err(err) => {
                self.all.clear();
                self.error = Some(format!("Can't open this folder: {err}").into());
            }
        }
        self.rebuild(o);
        self.prune_missing_selection();
    }

    pub fn resort(&mut self, o: &ViewOpts) {
        fsops::sort(&mut self.all, o.sort_key, o.sort_asc, o.folders_first, o.hidden_last);
        if self.search.is_some() {
            fsops::sort(&mut self.entries, o.sort_key, o.sort_asc, o.folders_first, o.hidden_last);
            self.rebuild_visual(o.group_by, self.list_cols.max(1));
        } else {
            self.rebuild(o);
        }
        self.prune_missing_selection();
    }

    /// Recomputes `entries` from `all` and the quick filter (not used while showing search results).
    pub fn rebuild(&mut self, o: &ViewOpts) {
        let q = self.filter.to_lowercase();
        self.entries = self
            .all
            .iter()
            .filter(|e| self.type_filter.matches(e) && (q.is_empty() || e.lname.contains(&q)))
            .cloned()
            .collect();
        self.rebuild_visual(o.group_by, self.list_cols.max(1));
    }

    pub fn rebuild_visual(&mut self, group_by: GroupBy, cols: usize) {
        let cols = cols.max(1);
        self.list_cols = cols;
        self.visual.clear();
        if self.entries.is_empty() {
            return;
        }
        if group_by == GroupBy::None {
            for chunk in self.entries.iter().enumerate().collect::<Vec<_>>().chunks(cols) {
                self.visual.push(VisualRow::Items(chunk.iter().map(|(i, _)| *i).collect()));
            }
            return;
        }
        let mut current = String::new();
        let mut bucket: Vec<usize> = Vec::new();
        let flush = |visual: &mut Vec<VisualRow>, bucket: &mut Vec<usize>| {
            for chunk in bucket.chunks(cols) {
                visual.push(VisualRow::Items(chunk.to_vec()));
            }
            bucket.clear();
        };
        for (i, e) in self.entries.iter().enumerate() {
            let label = fsops::group_label(e, group_by);
            if label != current {
                flush(&mut self.visual, &mut bucket);
                current = label.clone();
                self.visual.push(VisualRow::Header(label.into()));
            }
            bucket.push(i);
        }
        flush(&mut self.visual, &mut bucket);
    }

    pub fn visual_row_of(&self, entry_ix: usize) -> usize {
        self.visual
            .iter()
            .position(|r| matches!(r, VisualRow::Items(ixs) if ixs.contains(&entry_ix)))
            .unwrap_or(0)
    }

    pub fn path_at(&self, ix: usize) -> Option<PathBuf> {
        self.entries.get(ix).map(|e| e.path.clone())
    }

    pub fn index_of(&self, path: &Path) -> Option<usize> {
        self.entries.iter().position(|e| e.path == path)
    }

    pub fn cursor_index(&self) -> Option<usize> {
        self.cursor.as_ref().and_then(|p| self.index_of(p))
    }

    pub fn is_selected_ix(&self, ix: usize) -> bool {
        self.entries.get(ix).is_some_and(|e| self.selected.contains(&e.path))
    }

    /// Drops paths that disappeared from the listing. Filtered-out files stay selected.
    pub fn prune_missing_selection(&mut self) {
        let listed: BTreeSet<PathBuf> = self.entries.iter().chain(self.all.iter()).map(|e| e.path.clone()).collect();
        self.selected.retain(|p| listed.contains(p));
        if self.cursor.as_ref().is_some_and(|p| !listed.contains(p)) {
            self.cursor = None;
        }
        if self.anchor.as_ref().is_some_and(|p| !listed.contains(p)) {
            self.anchor = None;
        }
    }

    pub fn selected_paths(&self) -> Vec<PathBuf> {
        self.entries.iter().filter(|e| self.selected.contains(&e.path)).map(|e| e.path.clone()).collect()
    }

    /// True when at least one selected path is still visible after filtering.
    pub fn has_visible_selection(&self) -> bool {
        self.entries.iter().any(|e| self.selected.contains(&e.path))
    }

    pub fn selected_entries(&self) -> Vec<&Entry> {
        self.entries.iter().filter(|e| self.selected.contains(&e.path)).collect()
    }

    pub fn select_paths(&mut self, paths: &[PathBuf]) {
        self.select_paths_with_scroll(paths, true);
    }

    /// Restores a selection after a reload or filter without jumping the view back.
    pub fn select_paths_quietly(&mut self, paths: &[PathBuf]) {
        self.select_paths_with_scroll(paths, false);
    }

    fn select_paths_with_scroll(&mut self, paths: &[PathBuf], scroll: bool) {
        self.selected = paths.iter().cloned().collect();
        self.prune_missing_selection();
        if let Some(first) = self.selected_paths().into_iter().next() {
            let ix = self.index_of(&first);
            self.anchor = Some(first.clone());
            self.cursor = Some(first);
            if scroll {
                if let Some(ix) = ix {
                    self.scroll.scroll_to_item(self.visual_row_of(ix), gpui::ScrollStrategy::Nearest);
                }
            }
        } else {
            self.anchor = None;
        }
    }

    pub fn select_only(&mut self, ix: usize) {
        let Some(path) = self.path_at(ix) else { return };
        self.selected.clear();
        self.selected.insert(path.clone());
        self.anchor = Some(path.clone());
        self.cursor = Some(path);
    }

    pub fn toggle_ix(&mut self, ix: usize) {
        let Some(path) = self.path_at(ix) else { return };
        if !self.selected.remove(&path) {
            self.selected.insert(path.clone());
        }
        self.anchor = Some(path.clone());
        self.cursor = Some(path);
    }

    pub fn select_range(&mut self, from: usize, to: usize, additive: bool) {
        if !additive {
            self.selected.clear();
        }
        let (a, b) = (from.min(to), from.max(to));
        for i in a..=b {
            if let Some(path) = self.path_at(i) {
                self.selected.insert(path);
            }
        }
        if let Some(path) = self.path_at(to) {
            self.cursor = Some(path);
        }
    }

    pub fn select_all_visible(&mut self) {
        self.selected = self.entries.iter().map(|e| e.path.clone()).collect();
    }

    pub fn invert_visible(&mut self) {
        for e in &self.entries {
            if !self.selected.remove(&e.path) {
                self.selected.insert(e.path.clone());
            }
        }
    }

    pub fn clear_selection(&mut self) {
        self.selected.clear();
        self.anchor = None;
    }
}

#[derive(Clone)]
pub struct RubberBand {
    pub pane: usize,
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
    pub additive: bool,
    pub dragged: bool,
    pub base: BTreeSet<PathBuf>,
}

pub struct Tab {
    pub panes: Vec<Pane>,
    pub active_pane: usize,
}

impl Tab {
    pub fn new(path: PathBuf) -> Self {
        Self { panes: vec![Pane::new(path)], active_pane: 0 }
    }
}

// ----------------------------------------------------------------------------------------------
// Editing, menus, dialogs
// ----------------------------------------------------------------------------------------------

#[derive(Clone)]
pub enum Edit {
    Rename { path: PathBuf },
    Address,
    Palette,
    BulkPattern,
    TagName,
    SelectPattern,
    SettingsSearch,
}

#[derive(Clone)]
pub enum MenuAction {
    Open,
    OpenNewTab,
    OpenNewWindow,
    OpenInSplit(PathBuf),
    OpenPath(PathBuf),
    OpenPathNewTab(PathBuf),
    OpenWith(Arc<AppInfo>),
    OpenTerminal,
    Cut,
    Copy,
    Paste,
    Rename,
    Trash,
    DeletePermanent,
    NewFolder,
    NewFile,
    NewText,
    NewFolderWithSelection,
    CreateLink,
    Properties,
    CopyPath,
    CopyUri,
    Duplicate,
    CopyTo(PathBuf),
    MoveTo(PathBuf),
    CopyToPick,
    MoveToPick,
    PasteInto(PathBuf),
    ExtractTo,
    OpenContaining,
    RunFile,
    RunInTerminal,
    MountIso,
    MakeExecutable,
    OpenLinkTarget,
    InvertSelection,
    ShareBluetooth,
    ShareEmail,
    SetDefaultApp,
    Pin(PathBuf),
    Unpin(PathBuf),
    CompressAs(&'static str),
    Extract,
    OpenRemote(String),
    UnpinRemote(String),
    Tag(String),
    EditTags,
    DiskUsage,
    SetFolderIcon,
    ClearFolderIcon,
    Restore,
    RestoreTo,
    EmptyTrash,
    Service(Arc<crate::servicemenu::ServiceAction>),
    SortBy(SortKey),
    SortAsc(bool),
    ToggleFoldersFirst,
    ToggleHiddenLast,
    SetView(ViewMode),
    CopyToOther,
    MoveToOther,
    TogglePreview,
    ToggleDual,
    ToggleFoldersPanel,
    ToggleHidden,
    Refresh,
    Undo,
    Redo,
    SelectAll,
    SelectByName,
    FilterType(TypeFilter),
    Settings,
    GoBack,
    GoForward,
    GoUp,
    NewTab,
    CloseTab,
    ReopenTab,
    SmartExtract,
    GroupBy(GroupBy),
    BulkRename,
    SearchContents,
    HomePage,
    RotateLeft,
    RotateRight,
    SetWallpaper,
    PlayWith(&'static str),
    ExtractAudio,
    CopyHash(&'static str),
    CopyName,
    OpenEditor,
    SendDevice,
    HexDump,
    CompareFiles,
    OpenTerminalHere,
    ZoomIn,
    ZoomOut,
    ZoomReset,
    StatusCenter,
    MountDevice(String),
    UnmountDevice(String),
    EjectDevice(String),
    Noop,
}

#[derive(Clone)]
pub struct MenuItem {
    pub label: SharedString,
    /// `None` renders a separator (unless `sub` is non-empty).
    pub action: Option<MenuAction>,
    pub enabled: bool,
    pub checked: bool,
    pub color: Option<u32>,
    pub shortcut: Option<&'static str>,
    pub icon: Option<String>,
    pub sub: Vec<MenuItem>,
}

impl MenuItem {
    pub fn new(label: impl Into<SharedString>, action: MenuAction) -> Self {
        Self {
            label: label.into(),
            action: Some(action),
            enabled: true,
            checked: false,
            color: None,
            shortcut: None,
            icon: None,
            sub: Vec::new(),
        }
    }
    pub fn submenu(label: impl Into<SharedString>, sub: Vec<MenuItem>) -> Self {
        let mut m = Self::new(label, MenuAction::Noop);
        m.sub = sub;
        m
    }
    pub fn sep() -> Self {
        let mut m = Self::new("", MenuAction::Noop);
        m.action = None;
        m.enabled = false;
        m
    }
    pub fn enabled(mut self, on: bool) -> Self {
        self.enabled = on;
        self
    }
    pub fn checked(mut self, on: bool) -> Self {
        self.checked = on;
        self
    }
    pub fn color(mut self, c: u32) -> Self {
        self.color = Some(c);
        self
    }
    pub fn shortcut(mut self, s: &'static str) -> Self {
        self.shortcut = Some(s);
        self
    }
    pub fn icon(mut self, i: impl Into<String>) -> Self {
        self.icon = Some(i.into());
        self
    }
    pub fn is_sep(&self) -> bool {
        self.action.is_none()
    }
    pub fn has_sub(&self) -> bool {
        !self.sub.is_empty()
    }
}

pub struct Menu {
    pub pos: Point<Pixels>,
    pub items: Vec<MenuItem>,
    /// Keyboard/hover highlight in the top-level list.
    pub focus: Option<usize>,
    /// Which top-level row currently shows its submenu.
    pub open_sub: Option<usize>,
    /// Highlight inside the open submenu (keyboard).
    pub sub_focus: Option<usize>,
}

pub enum Dialog {
    Properties {
        paths: Vec<PathBuf>,
        props: Props,
        total: Option<(u64, u64)>,
        tab: u8,
        md5: Option<String>,
        sha1: Option<String>,
        sha256: Option<String>,
        sha512: Option<String>,
        hash_busy: Vec<String>,
        media: Option<crate::fsops::MediaDetails>,
        verify: String,
        pick_app: bool,
    },
    BulkRename { paths: Vec<PathBuf>, pattern: String },
    ConfirmDelete(Vec<PathBuf>),
    ConfirmTrash(Vec<PathBuf>),
    ConfirmClose,
    ConfirmQuitTransfer,
    MergeReview { items: Vec<PathBuf>, dest: PathBuf, cut: bool, rows: Vec<crate::fsops::MergeRow> },
    JournalRecover { path: PathBuf, summary: String },
    UpdateArchive { archive: PathBuf, member: PathBuf, cache: PathBuf },
    RestoreTo { ids: Vec<PathBuf>, dest: PathBuf, folders: Vec<(String, PathBuf)> },
    PickFolder {
        title: String,
        dest: PathBuf,
        folders: Vec<(String, PathBuf)>,
        items: Vec<PathBuf>,
        cut: bool,
        extract: bool,
    },
    PickDefaultApp {
        path: PathBuf,
        apps: Vec<AppInfo>,
    },
    Settings,
    Info { title: String, rows: Vec<(String, String)>, body: String },
    Tags,
    DiskUsage { path: PathBuf, rows: Option<Vec<(String, u64)>> },
    SelectPattern { pattern: String },
}

#[derive(Clone, Copy)]
pub enum NewKind {
    Folder,
    File,
    Text,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ResetAsk {
    Settings,
    Shortcuts,
}

pub enum OpState {
    Running,
    Done,
    Failed(String),
    Cancelled,
}

pub struct Operation {
    pub id: u64,
    pub title: SharedString,
    pub progress: Option<Arc<OpProgress>>,
    pub state: OpState,
}

pub struct PaletteCommand {
    pub label: SharedString,
    pub shortcut: &'static str,
    pub action: MenuAction,
}

pub struct PreviewData {
    pub title: SharedString,
    pub rows: Vec<(SharedString, SharedString)>,
    pub text: Option<String>,
    pub image: Option<PathBuf>,
    pub icon: Option<Arc<std::path::Path>>,
    pub is_dir: bool,
}

// ----------------------------------------------------------------------------------------------
// Drag and drop payload (also renders the drag chip)
// ----------------------------------------------------------------------------------------------

#[derive(Clone)]
pub struct DragFiles {
    pub paths: Arc<Vec<PathBuf>>,
    pub label: SharedString,
    pub pos: Point<Pixels>,
    pub theme: Theme,
}

impl Render for DragFiles {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().pl(self.pos.x + px(12.)).pt(self.pos.y + px(12.)).child(
            div()
                .px_3()
                .py_1()
                .rounded_md()
                .bg(rgb(self.theme.accent))
                .text_color(rgb(0x101010))
                .text_sm()
                .shadow_md()
                .child(self.label.clone()),
        )
    }
}

/// A Places entry being dragged to a new position in the sidebar.
#[derive(Clone)]
pub struct PinDrag {
    pub path: PathBuf,
    pub label: SharedString,
    pub theme: Theme,
}

impl Render for PinDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_3()
            .py_1()
            .rounded_md()
            .bg(rgb(self.theme.accent))
            .text_color(rgb(0x101010))
            .text_sm()
            .shadow_md()
            .child(self.label.clone())
    }
}

/// A tab being dragged, possibly out of the window to become its own window.
#[derive(Clone)]
pub struct TabDrag {
    pub ix: usize,
    pub title: SharedString,
    pub theme: Theme,
}

impl Render for TabDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_3()
            .py_1()
            .rounded_md()
            .bg(rgb(self.theme.surface))
            .border_1()
            .border_color(rgb(self.theme.border))
            .text_color(rgb(self.theme.text))
            .text_sm()
            .shadow_md()
            .child(self.title.clone())
    }
}

// ----------------------------------------------------------------------------------------------
// Settings
// ----------------------------------------------------------------------------------------------

pub struct Config {
    pub view: ViewMode,
    pub show_hidden: bool,
    pub preview: bool,
    pub sort_key: SortKey,
    pub sort_asc: bool,
    pub folders_first: bool,
    pub hidden_last: bool,
    pub pins: Vec<PathBuf>,
    pub single_click: bool,
    pub thumbnails: bool,
    pub grid_icon: u32,
    pub list_icon: u32,
    pub confirm_delete: bool,
    pub confirm_trash: bool,
    pub startup: Startup,
    pub last_path: Option<PathBuf>,
    pub status_bar: bool,
    pub theme: ThemeMode,
    pub folders_panel: bool,
    /// Colour tags in the sidebar, on the Home page, in menus and on file rows. Off by default.
    pub tags: bool,
    pub animations: bool,
    pub anim_speed: AnimSpeed,
    pub transparency: bool,
    pub backdrop: Backdrop,
    /// Opacity of the window chrome (tabs, toolbar, sidebar), 40–100.
    pub opacity: u32,
    /// Opacity of the file listing, 50–100.
    pub content_opacity: u32,
    /// Opacity of menus, dialogs and the command palette, 60–100.
    pub menu_opacity: u32,
    /// Show calculated folder sizes in the Size column. Off by default; walking trees is slow.
    pub folder_sizes: bool,
    pub group_by: GroupBy,
    /// When true, every folder uses the same layout. When false, each folder remembers its own.
    pub sync_views: bool,
    pub folder_views: std::collections::HashMap<PathBuf, FolderView>,
    pub show_extensions: bool,
    pub relative_dates: bool,
    pub density: Density,
    pub browse_archives: bool,
    pub checkboxes: bool,
    pub git_status: bool,
    pub show_recent: bool,
    pub show_quick: bool,
    pub menu_open_with: bool,
    pub menu_media: bool,
    pub menu_image: bool,
    pub menu_checksums: bool,
    pub menu_copy_name: bool,
    pub menu_copy_path: bool,
    pub menu_terminal: bool,
    pub menu_editor: bool,
    pub menu_share: bool,
    pub menu_compress: bool,
    pub menu_delete: bool,
    pub menu_hex: bool,
    /// Reopen the previous tabs and split on the next launch. Off by default.
    pub restore_session: bool,
    /// Sidebar Network section and saved shares. Off by default.
    pub show_network: bool,
    /// Register Files as the desktop default for folders. Off by default.
    pub default_file_manager: bool,
    pub menu_duplicate: bool,
    pub menu_run: bool,
    pub menu_mount: bool,
    pub menu_exec: bool,
    pub menu_copy_uri: bool,
    /// Send by Email in the context menu. Off by default.
    pub menu_email: bool,
    /// Extra tag names beyond the six colour presets.
    pub custom_tags: Vec<String>,
    pub folder_previews: bool,
    pub folder_counts: bool,
    pub dblclick_up: bool,
    pub confirm_close_tabs: bool,
    pub remember_window: bool,
    pub show_places: bool,
    pub show_devices: bool,
    pub show_trash: bool,
    pub search_everywhere_default: bool,
    /// New, Cut, Copy, Sort and View under the address bar. On by default.
    pub show_command_bar: bool,
    /// Hide the tab strip while only one tab is open. Off by default.
    pub hide_single_tab: bool,
    /// Breadcrumbs in the address bar. Off shows the full path as one line.
    pub address_breadcrumbs: bool,
    /// Sidebar width in pixels.
    pub sidebar_width: u32,
    /// Folder and file counts in the status bar.
    pub status_counts: bool,
    /// Selection name and size in the status bar.
    pub status_selection: bool,
    /// Free space in the status bar.
    pub status_free: bool,
    /// File size under each name in the icon grid. Off by default.
    pub grid_sizes: bool,
    /// Interface body text size in pixels, separate from icon size.
    pub ui_text: u32,
    /// Ask Replace, Keep both or Skip when a copy would overwrite. On by default.
    pub confirm_replace: bool,
    /// Hash each copied file and compare it with the source.
    pub verify_copy: bool,
    /// Shortcut id -> GPUI key binding.
    pub shortcuts: HashMap<String, String>,
    /// Middle-click a folder to open it in a new tab. On by default.
    pub middle_click_tab: bool,
    pub preferred_terminal: String,
    pub preferred_editor: String,
    pub win_x: Option<i32>,
    pub win_y: Option<i32>,
    pub win_w: Option<u32>,
    pub win_h: Option<u32>,
    /// Last Properties window size. Zero means the default.
    pub props_w: u32,
    pub props_h: u32,
    /// Details column widths in pixels.
    pub col_size: u32,
    pub col_date: u32,
    pub col_kind: u32,
    /// Folders opened recently, newest first.
    pub recent_dirs: Vec<PathBuf>,
    pub network_places: Vec<String>,
    pub session: Vec<SessionTab>,
    pub session_active: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionTab {
    pub active_pane: usize,
    pub panes: Vec<PathBuf>,
}

pub const OPACITY_MIN: u32 = 40;
pub const CONTENT_OPACITY_MIN: u32 = 50;
pub const MENU_OPACITY_MIN: u32 = 60;
pub const OPACITY_MAX: u32 = 100;
pub const OPACITY_STEP: u32 = 5;
pub const SIDEBAR_W_MIN: u32 = 168;
pub const SIDEBAR_W_MAX: u32 = 360;
pub const SIDEBAR_W_STEP: u32 = 16;
pub const SIDEBAR_W_DEFAULT: u32 = 232;
pub const UI_TEXT_MIN: u32 = 12;
pub const UI_TEXT_MAX: u32 = 18;
pub const UI_TEXT_DEFAULT: u32 = 14;

pub fn step_opacity(cur: u32, dir: i32, min: u32) -> u32 {
    let next = cur as i32 + dir * OPACITY_STEP as i32;
    next.clamp(min as i32, OPACITY_MAX as i32) as u32
}

pub fn step_sidebar(cur: u32, dir: i32) -> u32 {
    let next = cur as i32 + dir * SIDEBAR_W_STEP as i32;
    next.clamp(SIDEBAR_W_MIN as i32, SIDEBAR_W_MAX as i32) as u32
}

pub fn step_ui_text(cur: u32, dir: i32) -> u32 {
    (cur as i32 + dir).clamp(UI_TEXT_MIN as i32, UI_TEXT_MAX as i32) as u32
}

/// Body text is `text_sm` (0.875rem). Scale the window rem so that size matches `px_size`.
pub fn rem_for_ui_text(px_size: u32) -> f32 {
    px_size as f32 / 0.875
}

pub const GRID_SIZES: [u32; 6] = [32, 48, 64, 96, 128, 160];
pub const LIST_SIZES: [u32; 5] = [16, 22, 32, 48, 64];

impl Config {
    /// Defaults used before the saved file is read. Kept separate so tests do not touch the real config.
    pub fn defaults() -> Self {
        let home = fsops::home_dir();
        let mut pins: Vec<PathBuf> = vec![home.clone()];
        for (key, p) in fsops::user_dirs() {
            if key == "DESKTOP" {
                continue;
            }
            if p.is_dir() && *p != home && !pins.contains(p) {
                pins.push(p.clone());
            }
        }
        Config {
            view: ViewMode::Details,
            show_hidden: false,
            preview: false,
            sort_key: SortKey::Name,
            sort_asc: true,
            folders_first: true,
            hidden_last: false,
            pins,
            single_click: fsops::kde_single_click(),
            thumbnails: true,
            grid_icon: 64,
            list_icon: 22,
            confirm_delete: true,
            confirm_trash: false,
            startup: Startup::Home,
            last_path: None,
            status_bar: true,
            theme: ThemeMode::System,
            folders_panel: false,
            tags: false,
            animations: true,
            anim_speed: AnimSpeed::Normal,
            transparency: false,
            backdrop: Backdrop::Blurred,
            opacity: 82,
            content_opacity: 90,
            menu_opacity: 94,
            folder_sizes: false,
            group_by: GroupBy::None,
            sync_views: false,
            folder_views: std::collections::HashMap::new(),
            show_extensions: true,
            relative_dates: false,
            density: Density::Comfortable,
            browse_archives: true,
            checkboxes: false,
            git_status: true,
            show_recent: false,
            show_quick: false,
            menu_open_with: true,
            menu_media: true,
            menu_image: true,
            menu_checksums: false,
            menu_copy_name: false,
            menu_copy_path: true,
            menu_terminal: true,
            menu_editor: true,
            menu_share: true,
            menu_compress: true,
            menu_delete: false,
            menu_hex: false,
            restore_session: false,
            show_network: false,
            default_file_manager: false,
            menu_duplicate: true,
            menu_run: false,
            menu_mount: false,
            menu_exec: false,
            menu_copy_uri: false,
            menu_email: false,
            custom_tags: Vec::new(),
            folder_previews: true,
            folder_counts: false,
            dblclick_up: false,
            confirm_close_tabs: false,
            remember_window: true,
            show_places: true,
            show_devices: true,
            show_trash: true,
            search_everywhere_default: false,
            show_command_bar: true,
            hide_single_tab: false,
            address_breadcrumbs: true,
            sidebar_width: SIDEBAR_W_DEFAULT,
            status_counts: true,
            status_selection: true,
            status_free: true,
            grid_sizes: false,
            ui_text: UI_TEXT_DEFAULT,
            confirm_replace: true,
            verify_copy: false,
            shortcuts: HashMap::new(),
            middle_click_tab: true,
            preferred_terminal: String::new(),
            preferred_editor: String::new(),
            win_x: None,
            win_y: None,
            win_w: None,
            win_h: None,
            props_w: 920,
            props_h: 760,
            col_size: 80,
            col_date: 150,
            col_kind: 110,
            recent_dirs: Vec::new(),
            network_places: Vec::new(),
            session: Vec::new(),
            session_active: 0,
        }
    }

    #[cfg(test)]
    fn load_defaults_for_test() -> Self {
        Self::defaults()
    }

    pub fn load() -> Self {
        let Ok(raw) = fs::read_to_string(fsops::config_dir().join("config")) else { return Self::defaults() };
        Self::parse(&raw)
    }

    /// True when `raw` contains at least one kfiles settings key.
    pub fn is_settings(raw: &str) -> bool {
        raw.lines().any(|line| {
            line.split_once('=').is_some_and(|(key, _)| settings_key(key))
        })
    }

    /// Parse a saved config file. Missing keys keep the current defaults.
    pub fn parse(raw: &str) -> Self {
        let mut cfg = Self::defaults();
        let mut saved_pins = Vec::new();
        let mut saw_pins = false;
        let mut saw_quick = false;
        let mut saw_menu_path = false;
        let mut saw_open_with_back = false;
        let mut saw_copy_path_on = false;
        for line in raw.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            let on = v == "1";
            match k {
                "view" => {
                    cfg.view = match v {
                        "grid" => ViewMode::Grid,
                        "columns" => ViewMode::Columns,
                        "list" => ViewMode::List,
                        "cards" => ViewMode::Cards,
                        "adaptive" => ViewMode::Adaptive,
                        _ => ViewMode::Details,
                    }
                }
                "hidden" => cfg.show_hidden = on,
                "preview" => cfg.preview = on,
                "asc" => cfg.sort_asc = v != "0",
                "folders_first" => cfg.folders_first = on,
                "hidden_last" => cfg.hidden_last = on,
                "sort" => cfg.sort_key = SortKey::parse(v),
                "single_click" => cfg.single_click = on,
                "thumbnails" => cfg.thumbnails = on,
                "grid_icon" => cfg.grid_icon = v.parse().unwrap_or(64),
                "list_icon" => cfg.list_icon = v.parse().unwrap_or(22),
                "confirm_delete" => cfg.confirm_delete = on,
                "confirm_trash" => cfg.confirm_trash = on,
                "startup_last" => {
                    if on {
                        cfg.startup = Startup::Last;
                    }
                }
                "startup" => {
                    cfg.startup = match v {
                        "personal" => Startup::Personal,
                        "last" => Startup::Last,
                        _ => Startup::Home,
                    };
                }
                "last_path" => cfg.last_path = Some(PathBuf::from(v)),
                "status_bar" => cfg.status_bar = on,
                "folders_panel" => cfg.folders_panel = on,
                "tags" => cfg.tags = on,
                "animations" => cfg.animations = on,
                "anim_speed" => {
                    cfg.anim_speed = match v {
                        "slow" => AnimSpeed::Slow,
                        "fast" => AnimSpeed::Fast,
                        _ => AnimSpeed::Normal,
                    }
                }
                "transparency" => cfg.transparency = on,
                "backdrop" => {
                    cfg.backdrop = match v {
                        "clear" => Backdrop::Clear,
                        _ => Backdrop::Blurred,
                    }
                }
                "opacity" => cfg.opacity = v.parse().unwrap_or(82).clamp(OPACITY_MIN, OPACITY_MAX),
                "content_opacity" => {
                    cfg.content_opacity = v.parse().unwrap_or(90).clamp(CONTENT_OPACITY_MIN, OPACITY_MAX)
                }
                "menu_opacity" => cfg.menu_opacity = v.parse().unwrap_or(94).clamp(MENU_OPACITY_MIN, OPACITY_MAX),
                "folder_sizes" => cfg.folder_sizes = on,
                "group" => cfg.group_by = GroupBy::parse(v),
                "sync_views" => cfg.sync_views = on,
                "show_extensions" => cfg.show_extensions = on,
                "relative_dates" => cfg.relative_dates = on,
                "density" => {
                    cfg.density = match v {
                        "compact" => Density::Compact,
                        "spacious" => Density::Spacious,
                        _ => Density::Comfortable,
                    }
                }
                "browse_archives" => cfg.browse_archives = on,
                "checkboxes" => cfg.checkboxes = on,
                "git_status" => cfg.git_status = on,
                "show_recent" => cfg.show_recent = on,
                "show_quick" => {
                    saw_quick = true;
                    cfg.show_quick = on;
                }
                "menu_open_with" => cfg.menu_open_with = on,
                "open_with_back" => saw_open_with_back = on,
                "menu_media" => cfg.menu_media = on,
                "menu_image" => cfg.menu_image = on,
                "menu_checksums" => cfg.menu_checksums = on,
                "menu_copy_name" => cfg.menu_copy_name = on,
                "menu_copy_path" => {
                    saw_menu_path = true;
                    cfg.menu_copy_path = on;
                }
                "menu_terminal" => cfg.menu_terminal = on,
                "menu_editor" => cfg.menu_editor = on,
                "menu_share" => cfg.menu_share = on,
                "menu_compress" => cfg.menu_compress = on,
                "menu_delete" => cfg.menu_delete = on,
                "menu_hex" => cfg.menu_hex = on,
                "folder_view" => {
                    let mut parts = v.split('\t');
                    if let (Some(path), Some(view), Some(sort), Some(asc), Some(group)) =
                        (parts.next(), parts.next(), parts.next(), parts.next(), parts.next())
                    {
                        cfg.folder_views.insert(
                            PathBuf::from(path),
                            FolderView {
                                view: match view {
                                    "grid" => ViewMode::Grid,
                                    "columns" => ViewMode::Columns,
                                    "list" => ViewMode::List,
                                    "cards" => ViewMode::Cards,
                                    "adaptive" => ViewMode::Adaptive,
                                    _ => ViewMode::Details,
                                },
                                sort_key: SortKey::parse(sort),
                                sort_asc: asc != "0",
                                group_by: GroupBy::parse(group),
                            },
                        );
                    }
                }
                "theme" => {
                    cfg.theme = match v {
                        "dark" => ThemeMode::Dark,
                        "light" => ThemeMode::Light,
                        _ => ThemeMode::System,
                    }
                }
                "pins" => saw_pins = true,
                "pin" => saved_pins.push(PathBuf::from(v)),
                "restore_session" => cfg.restore_session = on,
                "show_network" => cfg.show_network = on,
                "default_file_manager" => cfg.default_file_manager = on,
                "menu_duplicate" => cfg.menu_duplicate = on,
                "menu_run" => cfg.menu_run = on,
                "menu_mount" => cfg.menu_mount = on,
                "menu_exec" => cfg.menu_exec = on,
                "menu_copy_uri" => cfg.menu_copy_uri = on,
                "menu_email" => cfg.menu_email = on,
                "copy_path_on" => saw_copy_path_on = on,
                "folder_previews" => cfg.folder_previews = on,
                "folder_counts" => cfg.folder_counts = on,
                "dblclick_up" => cfg.dblclick_up = on,
                "confirm_close_tabs" => cfg.confirm_close_tabs = on,
                "remember_window" => cfg.remember_window = on,
                "show_places" => cfg.show_places = on,
                "show_devices" => cfg.show_devices = on,
                "show_trash" => cfg.show_trash = on,
                "search_everywhere_default" => cfg.search_everywhere_default = on,
                "show_command_bar" => cfg.show_command_bar = on,
                "hide_single_tab" => cfg.hide_single_tab = on,
                "address_breadcrumbs" => cfg.address_breadcrumbs = on,
                "sidebar_width" => {
                    cfg.sidebar_width = v.parse().unwrap_or(SIDEBAR_W_DEFAULT).clamp(SIDEBAR_W_MIN, SIDEBAR_W_MAX)
                }
                "status_counts" => cfg.status_counts = on,
                "status_selection" => cfg.status_selection = on,
                "status_free" => cfg.status_free = on,
                "grid_sizes" => cfg.grid_sizes = on,
                "ui_text" => cfg.ui_text = v.parse().unwrap_or(UI_TEXT_DEFAULT).clamp(UI_TEXT_MIN, UI_TEXT_MAX),
                "confirm_replace" => cfg.confirm_replace = on,
                "verify_copy" => cfg.verify_copy = on,
                "shortcut" => {
                    if let Some((id, keys)) = v.split_once(':') {
                        if !id.is_empty() && !keys.is_empty() {
                            cfg.shortcuts.insert(id.to_string(), keys.to_string());
                        }
                    }
                }
                "middle_click_tab" => cfg.middle_click_tab = on,
                "preferred_terminal" => cfg.preferred_terminal = v.to_string(),
                "preferred_editor" => cfg.preferred_editor = v.to_string(),
                "win_x" => cfg.win_x = v.parse().ok(),
                "win_y" => cfg.win_y = v.parse().ok(),
                "win_w" => cfg.win_w = v.parse().ok(),
                "win_h" => cfg.win_h = v.parse().ok(),
                "props_w" => cfg.props_w = v.parse().unwrap_or(920).clamp(420, 4000),
                "props_h" => cfg.props_h = v.parse().unwrap_or(760).clamp(360, 3000),
                "col_size" => cfg.col_size = v.parse().unwrap_or(80).clamp(56, 240),
                "col_date" => cfg.col_date = v.parse().unwrap_or(150).clamp(90, 280),
                "col_kind" => cfg.col_kind = v.parse().unwrap_or(110).clamp(70, 240),
                "recent_dir" => {
                    let p = PathBuf::from(v);
                    if p.is_dir() && !cfg.recent_dirs.contains(&p) && cfg.recent_dirs.len() < 12 {
                        cfg.recent_dirs.push(p);
                    }
                }
                "net" => {
                    if fsops::is_remote_uri(v) && !cfg.network_places.iter().any(|u| u == v) {
                        cfg.network_places.push(v.to_string());
                    }
                }
                "custom_tag" => {
                    let name = v.trim();
                    if fsops::valid_tag_name(name) && !cfg.custom_tags.iter().any(|t| t.eq_ignore_ascii_case(name)) {
                        cfg.custom_tags.push(name.to_string());
                    }
                }
                "sactive" => cfg.session_active = v.parse().unwrap_or(0),
                "stab" => {
                    let mut parts = v.split('\t');
                    let active_pane = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
                    let panes: Vec<PathBuf> = parts.filter(|s| !s.is_empty()).map(PathBuf::from).collect();
                    if !panes.is_empty() {
                        cfg.session.push(SessionTab { active_pane, panes });
                    }
                }
                _ => {}
            }
        }
        if saw_pins {
            cfg.pins = saved_pins.into_iter().filter(|p| p.is_dir() && !fsops::is_desktop_dir(p)).collect();
        } else {
            cfg.pins.retain(|p| !fsops::is_desktop_dir(p));
        }
        if !saw_quick {
            cfg.show_quick = false;
            cfg.show_recent = false;
        }
        if !saw_menu_path {
            cfg.menu_checksums = false;
            cfg.menu_copy_name = false;
            cfg.menu_delete = false;
            cfg.menu_hex = false;
        }
        // Copy path used to start off. Turn it on once, then keep the user's choice.
        if !saw_copy_path_on {
            cfg.menu_copy_path = true;
        }
        // Open With was hidden by an earlier default. Bring it back once, then keep the user's choice.
        if !saw_open_with_back {
            cfg.menu_open_with = true;
        }
        cfg
    }
}

fn settings_key(key: &str) -> bool {
    matches!(
        key,
        "view" | "hidden" | "preview" | "asc" | "folders_first" | "hidden_last" | "sort" | "single_click"
            | "thumbnails" | "grid_icon" | "list_icon" | "confirm_delete" | "confirm_trash" | "startup_last"
            | "startup" | "last_path" | "status_bar" | "folders_panel" | "tags" | "animations" | "anim_speed"
            | "transparency" | "backdrop" | "opacity" | "content_opacity" | "menu_opacity" | "folder_sizes"
            | "group" | "sync_views" | "show_extensions" | "relative_dates" | "density" | "browse_archives"
            | "checkboxes" | "git_status" | "show_recent" | "show_quick" | "menu_open_with" | "open_with_back"
            | "menu_media" | "menu_image" | "menu_checksums" | "menu_copy_name" | "menu_copy_path"
            | "menu_terminal" | "menu_editor" | "menu_share" | "menu_compress" | "menu_delete" | "menu_hex"
            | "folder_view" | "theme" | "pins" | "pin" | "restore_session" | "show_network"
            | "default_file_manager" | "menu_duplicate" | "menu_run" | "menu_mount" | "menu_exec"
            | "menu_copy_uri" | "menu_email" | "copy_path_on" | "folder_previews" | "folder_counts"
            | "dblclick_up" | "confirm_close_tabs" | "remember_window" | "show_places" | "show_devices"
            | "show_trash" | "search_everywhere_default" | "show_command_bar" | "hide_single_tab"
            | "address_breadcrumbs" | "sidebar_width" | "status_counts" | "status_selection" | "status_free"
            | "grid_sizes" | "ui_text" | "confirm_replace" | "verify_copy" | "shortcut" | "middle_click_tab"
            | "preferred_terminal" | "preferred_editor" | "win_x" | "win_y" | "win_w" | "win_h" | "props_w"
            | "props_h" | "col_size" | "col_date" | "col_kind" | "recent_dir" | "net" | "custom_tag"
            | "sactive" | "stab"
    )
}

impl Config {
    /// Everyday context-menu items. Advanced tools stay off.
    pub fn apply_simple_menu(&mut self) {
        self.menu_open_with = true;
        self.menu_media = true;
        self.menu_image = true;
        self.menu_checksums = false;
        self.menu_copy_name = false;
        self.menu_copy_path = true;
        self.menu_terminal = true;
        self.menu_editor = true;
        self.menu_share = true;
        self.menu_compress = true;
        self.menu_delete = false;
        self.menu_hex = false;
        self.menu_duplicate = true;
        self.menu_run = false;
        self.menu_mount = false;
        self.menu_exec = false;
        self.menu_copy_uri = false;
        self.menu_email = false;
    }

    /// Extra file, archive, media and advanced actions. Delete and email stay off.
    pub fn apply_power_menu(&mut self) {
        self.apply_simple_menu();
        self.menu_checksums = true;
        self.menu_copy_name = true;
        self.menu_hex = true;
        self.menu_run = true;
        self.menu_mount = true;
        self.menu_exec = true;
        self.menu_copy_uri = true;
    }

    pub fn encode(&self) -> String {
        let sort = self.sort_key.as_str();
        let theme = match self.theme {
            ThemeMode::System => "system",
            ThemeMode::Dark => "dark",
            ThemeMode::Light => "light",
        };
        let b = |x: bool| x as u8;
        let mut s = format!(
            "view={}\nhidden={}\npreview={}\nsort={}\nasc={}\nfolders_first={}\nhidden_last={}\nsingle_click={}\nthumbnails={}\n\
             grid_icon={}\nlist_icon={}\nconfirm_delete={}\nconfirm_trash={}\nstartup_last={}\nstatus_bar={}\n\
             folders_panel={}\ntags={}\nanimations={}\nanim_speed={}\ntransparency={}\nbackdrop={}\n\
             opacity={}\ncontent_opacity={}\nmenu_opacity={}\nfolder_sizes={}\ngroup={}\nsync_views={}\ntheme={}\n\
             startup={}\nshow_extensions={}\nrelative_dates={}\ndensity={}\nbrowse_archives={}\ncheckboxes={}\ngit_status={}\nshow_recent={}\nshow_quick={}\n\
             menu_open_with={}\nmenu_media={}\nmenu_image={}\nmenu_checksums={}\nmenu_copy_name={}\nmenu_copy_path={}\nmenu_terminal={}\nmenu_editor={}\nmenu_share={}\nmenu_compress={}\nmenu_delete={}\nmenu_hex={}\nrestore_session={}\nshow_network={}\ndefault_file_manager={}\npins=1\n",
            match self.view {
                ViewMode::Grid => "grid",
                ViewMode::Columns => "columns",
                ViewMode::List => "list",
                ViewMode::Cards => "cards",
                ViewMode::Adaptive => "adaptive",
                ViewMode::Details => "details",
            },
            b(self.show_hidden),
            b(self.preview),
            sort,
            b(self.sort_asc),
            b(self.folders_first),
            b(self.hidden_last),
            b(self.single_click),
            b(self.thumbnails),
            self.grid_icon,
            self.list_icon,
            b(self.confirm_delete),
            b(self.confirm_trash),
            b(self.startup == Startup::Last),
            b(self.status_bar),
            b(self.folders_panel),
            b(self.tags),
            b(self.animations),
            match self.anim_speed {
                AnimSpeed::Slow => "slow",
                AnimSpeed::Normal => "normal",
                AnimSpeed::Fast => "fast",
            },
            b(self.transparency),
            match self.backdrop {
                Backdrop::Clear => "clear",
                Backdrop::Blurred => "blurred",
            },
            self.opacity,
            self.content_opacity,
            self.menu_opacity,
            b(self.folder_sizes),
            self.group_by.key(),
            b(self.sync_views),
            theme,
            match self.startup {
                Startup::Personal => "personal",
                Startup::Last => "last",
                Startup::Home => "home",
            },
            b(self.show_extensions),
            b(self.relative_dates),
            match self.density {
                Density::Compact => "compact",
                Density::Spacious => "spacious",
                Density::Comfortable => "comfortable",
            },
            b(self.browse_archives),
            b(self.checkboxes),
            b(self.git_status),
            b(self.show_recent),
            b(self.show_quick),
            b(self.menu_open_with),
            b(self.menu_media),
            b(self.menu_image),
            b(self.menu_checksums),
            b(self.menu_copy_name),
            b(self.menu_copy_path),
            b(self.menu_terminal),
            b(self.menu_editor),
            b(self.menu_share),
            b(self.menu_compress),
            b(self.menu_delete),
            b(self.menu_hex),
            b(self.restore_session),
            b(self.show_network),
            b(self.default_file_manager),
        );
        if let Some(p) = &self.last_path {
            s.push_str(&format!("last_path={}\n", p.display()));
        }
        for p in &self.pins {
            if fsops::is_desktop_dir(p) {
                continue;
            }
            s.push_str(&format!("pin={}\n", p.display()));
        }
        for uri in &self.network_places {
            s.push_str(&format!("net={uri}\n"));
        }
        s.push_str(&format!("sactive={}\n", self.session_active));
        for tab in &self.session {
            let panes = tab.panes.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join("\t");
            s.push_str(&format!("stab={}\t{}\n", tab.active_pane, panes));
        }
        if !self.sync_views {
            for (path, fv) in &self.folder_views {
                let view = match fv.view {
                    ViewMode::Grid => "grid",
                    ViewMode::Columns => "columns",
                    ViewMode::List => "list",
                    ViewMode::Cards => "cards",
                    ViewMode::Adaptive => "adaptive",
                    ViewMode::Details => "details",
                };
                let sort = fv.sort_key.as_str();
                s.push_str(&format!(
                    "folder_view={}\t{}\t{}\t{}\t{}\n",
                    path.display(),
                    view,
                    sort,
                    fv.sort_asc as u8,
                    fv.group_by.key()
                ));
            }
        }
        s.push_str(&format!(
            "menu_duplicate={}\nmenu_run={}\nmenu_mount={}\nmenu_exec={}\nmenu_copy_uri={}\n\
             folder_previews={}\nfolder_counts={}\ndblclick_up={}\nconfirm_close_tabs={}\nremember_window={}\n\
             show_places={}\nshow_devices={}\nshow_trash={}\nsearch_everywhere_default={}\n\
             show_command_bar={}\nhide_single_tab={}\naddress_breadcrumbs={}\nsidebar_width={}\n\
             status_counts={}\nstatus_selection={}\nstatus_free={}\ngrid_sizes={}\nui_text={}\n\
             confirm_replace={}\nmiddle_click_tab={}\npreferred_terminal={}\npreferred_editor={}\n\
             open_with_back=1\nmenu_email={}\ncopy_path_on=1\n",
            b(self.menu_duplicate),
            b(self.menu_run),
            b(self.menu_mount),
            b(self.menu_exec),
            b(self.menu_copy_uri),
            b(self.folder_previews),
            b(self.folder_counts),
            b(self.dblclick_up),
            b(self.confirm_close_tabs),
            b(self.remember_window),
            b(self.show_places),
            b(self.show_devices),
            b(self.show_trash),
            b(self.search_everywhere_default),
            b(self.show_command_bar),
            b(self.hide_single_tab),
            b(self.address_breadcrumbs),
            self.sidebar_width,
            b(self.status_counts),
            b(self.status_selection),
            b(self.status_free),
            b(self.grid_sizes),
            self.ui_text,
            b(self.confirm_replace),
            b(self.middle_click_tab),
            self.preferred_terminal,
            self.preferred_editor,
            b(self.menu_email),
        ));
        s.push_str(&format!("verify_copy={}\n", b(self.verify_copy)));
        for (id, keys) in &self.shortcuts {
            s.push_str(&format!("shortcut={id}:{keys}\n"));
        }
        if let (Some(x), Some(y), Some(w), Some(h)) = (self.win_x, self.win_y, self.win_w, self.win_h) {
            s.push_str(&format!("win_x={x}\nwin_y={y}\nwin_w={w}\nwin_h={h}\n"));
        }
        s.push_str(&format!(
            "props_w={}\nprops_h={}\ncol_size={}\ncol_date={}\ncol_kind={}\n",
            self.props_w, self.props_h, self.col_size, self.col_date, self.col_kind
        ));
        for dir in &self.recent_dirs {
            s.push_str(&format!("recent_dir={}\n", dir.display()));
        }
        for tag in &self.custom_tags {
            s.push_str(&format!("custom_tag={tag}\n"));
        }
        s
    }

    pub fn save(&self) {
        let dir = fsops::config_dir();
        let _ = fs::create_dir_all(&dir);
        let _ = fs::write(dir.join("config"), self.encode());
    }

    pub fn opts(&self) -> ViewOpts {
        ViewOpts {
            show_hidden: self.show_hidden,
            sort_key: self.sort_key,
            sort_asc: self.sort_asc,
            folders_first: self.folders_first,
            hidden_last: self.hidden_last,
            show_tags: self.tags,
            group_by: self.group_by,
        }
    }

    pub fn remember_folder_view(&mut self, path: &PathBuf) {
        if self.sync_views || fsops::is_home_page(path) {
            return;
        }
        self.folder_views.insert(
            path.clone(),
            FolderView {
                view: self.view,
                sort_key: self.sort_key,
                sort_asc: self.sort_asc,
                group_by: self.group_by,
            },
        );
        if self.folder_views.len() > 400 {
            if let Some(old) = self.folder_views.keys().next().cloned() {
                self.folder_views.remove(&old);
            }
        }
    }

    pub fn apply_folder_view(&mut self, path: &PathBuf) {
        if self.sync_views {
            return;
        }
        if let Some(fv) = self.folder_views.get(path).copied() {
            self.view = fv.view;
            self.sort_key = fv.sort_key;
            self.sort_asc = fv.sort_asc;
            self.group_by = fv.group_by;
        }
    }

    pub fn chrome_alpha(&self) -> f32 {
        if self.transparency { self.opacity as f32 / 100.0 } else { 1.0 }
    }

    pub fn content_alpha(&self) -> f32 {
        if self.transparency { self.content_opacity as f32 / 100.0 } else { 1.0 }
    }

    pub fn menu_alpha(&self) -> f32 {
        if self.transparency { self.menu_opacity as f32 / 100.0 } else { 1.0 }
    }

    pub fn window_background(&self) -> gpui::WindowBackgroundAppearance {
        if !self.transparency {
            gpui::WindowBackgroundAppearance::Opaque
        } else if self.backdrop == Backdrop::Blurred {
            gpui::WindowBackgroundAppearance::Blurred
        } else {
            gpui::WindowBackgroundAppearance::Transparent
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags_start_off_and_opacity_steps_stay_in_range() {
        assert!(!Config::load_defaults_for_test().tags);
        assert_eq!(step_opacity(40, -1, OPACITY_MIN), 40);
        assert_eq!(step_opacity(100, 1, OPACITY_MIN), 100);
        assert_eq!(step_opacity(82, 1, OPACITY_MIN), 87);
        assert_eq!(AnimSpeed::Normal.scale(100), 100);
        assert!(AnimSpeed::Slow.scale(100) > 100);
        assert!(AnimSpeed::Fast.scale(100) < 100);
        let mut cfg = Config::load_defaults_for_test();
        assert_eq!(cfg.chrome_alpha(), 1.0);
        cfg.transparency = true;
        cfg.opacity = 80;
        assert!((cfg.chrome_alpha() - 0.8).abs() < f32::EPSILON);
        assert_eq!(cfg.window_background(), gpui::WindowBackgroundAppearance::Blurred);
        cfg.backdrop = Backdrop::Clear;
        assert_eq!(cfg.window_background(), gpui::WindowBackgroundAppearance::Transparent);
        assert!(cfg.show_extensions);
        assert!(!cfg.checkboxes);
        assert!(cfg.git_status);
        assert!(cfg.browse_archives);
        assert_eq!(cfg.startup, Startup::Home);
        assert_eq!(Density::Compact.min_row(), 24.0);
        let (grid_w, grid_h) = grid_dims_for(96, Density::Comfortable, false);
        assert!(grid_w > 140.0, "grid cells should leave room around a 96px icon: {grid_w}");
        assert!(grid_h > 96.0 + Density::Comfortable.grid_label_h());
        assert_eq!(tile_cols(1000.0, grid_w, Density::Comfortable), 6);
        assert!(tile_cols(400.0, grid_w, Density::Comfortable) >= 1);
        assert!(!cfg.show_recent);
        assert!(!cfg.show_quick);
        assert!(cfg.pins.iter().all(|p| !fsops::is_desktop_dir(p)));
        assert!(cfg.menu_media);
        assert!(!cfg.menu_checksums);
        assert!(cfg.menu_open_with);
        assert!(!cfg.menu_copy_name);
        assert!(cfg.menu_copy_path);
        assert!(!cfg.menu_email);
        assert!(!cfg.menu_delete);
        assert!(!cfg.menu_hex);
        assert!(!cfg.restore_session);
        assert!(!cfg.show_network);
        assert!(!cfg.default_file_manager);
        assert!(cfg.menu_duplicate);
        assert!(!cfg.menu_run && !cfg.menu_mount && !cfg.menu_exec && !cfg.menu_copy_uri);
        assert!(cfg.folder_previews && cfg.show_places && cfg.show_devices && cfg.show_trash);
        assert!(!cfg.folder_counts && !cfg.dblclick_up && !cfg.confirm_close_tabs);
        assert!(cfg.remember_window);
        assert_eq!(kind_column_width(110, false), 110);
        assert_eq!(kind_column_width(110, true), 220);
        assert_eq!(kind_column_width(240, true), 240);
        assert!(!cfg.search_everywhere_default);
        assert!(cfg.show_command_bar && cfg.address_breadcrumbs && cfg.status_counts && cfg.status_selection && cfg.status_free);
        assert!(!cfg.hide_single_tab && !cfg.grid_sizes);
        assert!(cfg.confirm_replace && cfg.middle_click_tab);
        assert_eq!(cfg.sidebar_width, SIDEBAR_W_DEFAULT);
        assert_eq!(cfg.ui_text, UI_TEXT_DEFAULT);
        let old = Config::parse("animations=0\nanim_speed=fast\nmenu_copy_path=0\nmenu_share=1\n");
        assert!(!old.animations);
        assert!(matches!(old.anim_speed, AnimSpeed::Fast));
        assert!(old.menu_copy_path, "old configs get Copy path once");
        assert!(!old.menu_email);
        let kept = Config::parse("menu_copy_path=0\ncopy_path_on=1\nmenu_email=1\nshortcut=copy:ctrl-c\n");
        assert!(!kept.menu_copy_path);
        assert!(kept.menu_email);
        assert_eq!(kept.shortcuts.get("copy").map(String::as_str), Some("ctrl-c"));
        assert!(Config::is_settings(&kept.encode()));
        assert!(Config::is_settings("view=list\n"));
        assert!(!Config::is_settings("hello world\nfoo=bar\n"));
        assert!(!Config::is_settings(""));
        let round = Config::parse(&kept.encode());
        assert!(!round.menu_copy_path);
        assert!(round.menu_email);
        assert_eq!(round.shortcuts.get("copy").map(String::as_str), Some("ctrl-c"));
        assert!(round.encode().contains("copy_path_on=1"));
        let mut simple = Config::defaults();
        simple.apply_power_menu();
        assert!(simple.menu_checksums && simple.menu_hex && simple.menu_exec);
        simple.apply_simple_menu();
        assert!(!simple.menu_checksums && simple.menu_copy_path && !simple.menu_email);
        assert_eq!(step_sidebar(SIDEBAR_W_MIN, -1), SIDEBAR_W_MIN);
        assert_eq!(step_ui_text(UI_TEXT_MAX, 1), UI_TEXT_MAX);
        let (_, plain) = grid_dims_for(96, Density::Comfortable, false);
        let (_, sized) = grid_dims_for(96, Density::Comfortable, true);
        assert!(sized > plain);
        assert!((rem_for_ui_text(14) - 16.0).abs() < 0.01);
    }

    #[test]
    fn grid_selection_scrolls_to_the_visual_row() {
        let mut pane = Pane::new(std::path::PathBuf::from("/tmp"));
        pane.entries = (0..10)
            .map(|i| crate::fsops::Entry {
                name: format!("f{i}").into(),
                path: std::path::PathBuf::from(format!("/tmp/f{i}")),
                is_dir: false,
                is_symlink: false,
                size: 1,
                modified: None,
                created: None,
                accessed: None,
                rating: 0,
                comment: "".into(),
                kind: "file".into(),
                size_text: "1 B".into(),
                date_text: "".into(),
                icon: None,
                thumb: None,
                folder_previews: Vec::new(),
                is_image: false,
                thumb_kind: None,
                tags: Vec::new(),
                subtitle: "".into(),
                origin: "".into(),
                deleted: None,
                trash_id: None,
                hidden: false,
                lname: format!("f{i}"),
            })
            .collect();
        pane.rebuild_visual(GroupBy::None, 3);
        assert_eq!(pane.list_cols, 3);
        assert_eq!(pane.visual_row_of(0), 0);
        assert_eq!(pane.visual_row_of(7), 2);
        assert_eq!(pane.visual_row_of(9), 3);
    }

    fn dummy_entry(name: &str) -> crate::fsops::Entry {
        crate::fsops::Entry {
            name: name.into(),
            path: std::path::PathBuf::from(format!("/tmp/{name}")),
            is_dir: false,
            is_symlink: false,
            size: 1,
            modified: None,
            created: None,
            accessed: None,
            rating: 0,
            comment: "".into(),
            kind: "file".into(),
            size_text: "1 B".into(),
            date_text: "".into(),
            icon: None,
            thumb: None,
            folder_previews: Vec::new(),
            is_image: false,
            thumb_kind: None,
            tags: Vec::new(),
            subtitle: "".into(),
            origin: "".into(),
            deleted: None,
            trash_id: None,
            hidden: false,
            lname: name.to_lowercase(),
        }
    }

    fn test_opts() -> ViewOpts {
        ViewOpts {
            show_hidden: true,
            sort_key: SortKey::Name,
            sort_asc: true,
            folders_first: true,
            hidden_last: false,
            show_tags: false,
            group_by: GroupBy::None,
        }
    }

    #[test]
    fn selection_follows_paths_through_filter_and_reorder() {
        let mut pane = Pane::new(std::path::PathBuf::from("/tmp"));
        pane.all = vec![dummy_entry("alpha.txt"), dummy_entry("beta.txt"), dummy_entry("gamma.txt")];
        pane.entries = pane.all.clone();
        pane.select_only(1);
        assert_eq!(pane.selected_paths(), vec![std::path::PathBuf::from("/tmp/beta.txt")]);

        pane.filter = "gamma".into();
        pane.rebuild(&test_opts());
        assert_eq!(pane.entries.len(), 1);
        assert!(pane.selected.contains(&std::path::PathBuf::from("/tmp/beta.txt")));
        assert!(pane.selected_paths().is_empty());
        assert!(!pane.has_visible_selection());

        pane.filter.clear();
        pane.rebuild(&test_opts());
        assert_eq!(pane.selected_paths(), vec![std::path::PathBuf::from("/tmp/beta.txt")]);
        assert!(pane.has_visible_selection());
        assert_eq!(pane.cursor.as_deref(), Some(std::path::Path::new("/tmp/beta.txt")));

        pane.all.reverse();
        pane.rebuild(&test_opts());
        assert_eq!(pane.entries[0].name.to_string(), "gamma.txt");
        assert_eq!(pane.selected_paths(), vec![std::path::PathBuf::from("/tmp/beta.txt")]);
        assert_eq!(pane.cursor_index(), Some(1));
    }
}
