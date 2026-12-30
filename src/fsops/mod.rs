//! Linux-native backend: directory model, icon themes, freedesktop thumbnails and tags (xattr),
//! mounted drives, file operations (copy/move/trash/undo), search, archives, properties.

use std::{
    cmp::Ordering,
    collections::{HashMap, HashSet},
    ffi::{OsStr, OsString},
    fs, io::{self, Read},
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{
        Arc, LazyLock, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering as AtomicOrdering},
    },
    time::{Instant, SystemTime},
};

use chrono::{DateTime, Local};
use gpui::SharedString;

use crate::cmd::Command;

// ----------------------------------------------------------------------------------------------
// Entries
// ----------------------------------------------------------------------------------------------

#[derive(Clone)]
#[allow(dead_code)]
pub struct Entry {
    pub name: SharedString,
    pub path: PathBuf,
    pub is_dir: bool,
    pub is_symlink: bool,
    pub size: u64,
    pub modified: Option<SystemTime>,
    pub created: Option<SystemTime>,
    pub accessed: Option<SystemTime>,
    pub rating: u8,
    pub comment: SharedString,
    pub kind: SharedString,
    pub size_text: SharedString,
    pub date_text: SharedString,
    pub icon: Option<Arc<Path>>,
    /// Freedesktop thumbnail (or the image itself when it is small) for image files.
    pub thumb: Option<Arc<Path>>,
    /// Up to four media previews for a folder, drawn the way Dolphin does.
    pub folder_previews: Vec<Arc<Path>>,
    pub is_image: bool,
    pub thumb_kind: Option<ThumbKind>,
    pub tags: Vec<SharedString>,
    /// Parent folder, shown in search results.
    pub subtitle: SharedString,
    /// Original folder of a Trash item.
    pub origin: SharedString,
    /// When a Trash item was deleted.
    pub deleted: Option<SystemTime>,
    /// The `.trashinfo` record for this Trash item.
    pub trash_id: Option<PathBuf>,
    pub hidden: bool,
    pub lname: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThumbKind {
    Image,
    Video,
    Pdf,
    Folder,
    AppImage,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SortKey {
    Name,
    Modified,
    Created,
    Accessed,
    Kind,
    Size,
    Rating,
    Tags,
    Comment,
}

impl SortKey {
    pub fn as_str(self) -> &'static str {
        match self {
            SortKey::Name => "name",
            SortKey::Modified => "modified",
            SortKey::Created => "created",
            SortKey::Accessed => "accessed",
            SortKey::Kind => "kind",
            SortKey::Size => "size",
            SortKey::Rating => "rating",
            SortKey::Tags => "tags",
            SortKey::Comment => "comment",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "modified" => SortKey::Modified,
            "created" => SortKey::Created,
            "accessed" => SortKey::Accessed,
            "kind" => SortKey::Kind,
            "size" => SortKey::Size,
            "rating" => SortKey::Rating,
            "tags" => SortKey::Tags,
            "comment" => SortKey::Comment,
            _ => SortKey::Name,
        }
    }
}

pub fn home_dir() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"))
}

pub fn config_dir() -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".config"));
    base.join("kfiles")
}

pub fn cache_dir() -> PathBuf {
    cache_home().join("kfiles")
}

pub fn trash_files_dir() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".local/share"))
        .join("Trash/files")
}

fn is_image_ext(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase()).as_deref(),
        Some("png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "svg" | "ico" | "tif" | "tiff")
    )
}

pub fn is_archive(path: &Path) -> bool {
    let n = path.file_name().and_then(|n| n.to_str()).unwrap_or("").to_ascii_lowercase();
    const EXTS: &[&str] = &[
        ".zip", ".zipx", ".jar", ".apk", ".war", ".ear", ".cbz", ".tar", ".tar.gz", ".tgz", ".tar.xz", ".txz",
        ".tar.bz2", ".tbz", ".tbz2", ".tar.zst", ".tzst", ".tar.lz", ".tar.lzma", ".7z", ".rar", ".cbr", ".gz",
        ".xz", ".bz2", ".zst", ".lz", ".lzma", ".z", ".iso", ".cab", ".deb", ".rpm", ".cpio", ".ar", ".lzh",
        ".lha", ".xar", ".wim", ".dmg",
    ];
    EXTS.iter().any(|e| n.ends_with(e))
}

pub fn hidden_name(name: &OsStr) -> bool {
    name.as_encoded_bytes().starts_with(b".")
}

pub fn make_entry(path: PathBuf, meta: Option<fs::Metadata>, is_symlink: bool, _with_tags: bool) -> Entry {
    let name = clean_name(&path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "/".into()));
    let (is_dir, size, modified, created, accessed) = match &meta {
        Some(m) => {
            let modified = m.modified().ok();
            (m.is_dir(), if m.is_dir() { 0 } else { m.len() }, modified, m.created().ok().or(modified), m.accessed().ok())
        }
        None => (false, 0, None, None, None),
    };
    let kind = if is_dir {
        "Folder".to_string()
    } else {
        match path.extension().and_then(|e| e.to_str()) {
            Some(ext) if !ext.is_empty() => format!("{} file", ext.to_uppercase()),
            _ => "File".to_string(),
        }
    };
    let kind = if is_symlink { format!("{kind} (link)") } else { kind };
    let is_image = !is_dir && is_image_ext(&path);
    let thumb_kind = if is_dir { Some(ThumbKind::Folder) } else { thumb_kind(&path) };
    let folder_previews = if is_dir { cached_folder_previews(&path, modified) } else { Vec::new() };
    let thumb = if is_dir {
        folder_previews.first().cloned()
    } else if thumb_kind.is_some() {
        cached_thumbnail(&path, modified)
    } else if is_image && size < 1024 * 1024 {
        // SVG: GPUI renders it directly.
        Some(Arc::from(path.as_path()))
    } else {
        None
    };
    Entry {
        lname: name.to_lowercase(),
        hidden: name.starts_with('.'),
        icon: resolve_icon(&path, is_dir),
        tags: read_tags(&path),
        rating: read_rating(&path),
        comment: read_comment(&path),
        size_text: if is_dir { SharedString::default() } else { format_size(size).into() },
        date_text: modified.map(format_time).unwrap_or_default().into(),
        subtitle: SharedString::default(),
        origin: SharedString::default(),
        deleted: None,
        trash_id: None,
        name: name.into(),
        path,
        is_dir,
        is_symlink,
        size,
        modified,
        created,
        accessed,
        kind: kind.into(),
        is_image,
        thumb_kind,
        thumb,
        folder_previews,
    }
}

/// Fills Original Location and Date Deleted for items shown in Trash.
pub fn annotate_trash(entries: &mut [Entry]) {
    let Ok(items) = trash::os_limited::list() else { return };
    for entry in entries {
        let Some(item) = trash_item_for_path(&items, &entry.path) else { continue };
        entry.trash_id = Some(PathBuf::from(&item.id));
        entry.origin = item.original_parent.display().to_string().into();
        if item.time_deleted > 0 {
            let deleted = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(item.time_deleted as u64);
            entry.deleted = Some(deleted);
            entry.modified = Some(deleted);
            entry.date_text = format_time(deleted).into();
        }
    }
}

pub fn read_dir(path: &Path, show_hidden: bool, with_tags: bool) -> io::Result<Vec<Entry>> {
    let mut raw = Vec::new();
    for item in fs::read_dir(path)? {
        let Ok(item) = item else { continue };
        if !show_hidden && hidden_name(&item.file_name()) {
            continue;
        }
        raw.push(item);
    }
    let with_tags = with_tags && raw.len() <= 20_000;
    let mut out = Vec::with_capacity(raw.len());
    for item in raw {
        let p = item.path();
        let is_symlink = item.file_type().map(|t| t.is_symlink()).unwrap_or(false);
        let meta = fs::metadata(&p).or_else(|_| item.metadata()).ok();
        out.push(make_entry(p, meta, is_symlink, with_tags));
    }
    Ok(out)
}

pub fn sort(entries: &mut [Entry], key: SortKey, ascending: bool, folders_first: bool, hidden_last: bool) {
    entries.sort_by(|a, b| {
        if folders_first {
            let dirs_first = b.is_dir.cmp(&a.is_dir);
            if dirs_first != Ordering::Equal {
                return dirs_first;
            }
        }
        if hidden_last {
            let visible_first = a.hidden.cmp(&b.hidden);
            if visible_first != Ordering::Equal {
                return visible_first;
            }
        }
        let ord = match key {
            SortKey::Name => natural_cmp(&a.lname, &b.lname),
            SortKey::Modified => a.modified.cmp(&b.modified).then_with(|| natural_cmp(&a.lname, &b.lname)),
            SortKey::Created => a.created.cmp(&b.created).then_with(|| natural_cmp(&a.lname, &b.lname)),
            SortKey::Accessed => a.accessed.cmp(&b.accessed).then_with(|| natural_cmp(&a.lname, &b.lname)),
            SortKey::Kind => a.kind.cmp(&b.kind).then_with(|| natural_cmp(&a.lname, &b.lname)),
            SortKey::Size => a.size.cmp(&b.size).then_with(|| natural_cmp(&a.lname, &b.lname)),
            SortKey::Rating => a.rating.cmp(&b.rating).then_with(|| natural_cmp(&a.lname, &b.lname)),
            SortKey::Tags => tag_sort_key(a).cmp(&tag_sort_key(b)).then_with(|| natural_cmp(&a.lname, &b.lname)),
            SortKey::Comment => a.comment.to_lowercase().cmp(&b.comment.to_lowercase()).then_with(|| natural_cmp(&a.lname, &b.lname)),
        };
        if ascending { ord } else { ord.reverse() }
    });
}

fn tag_sort_key(e: &Entry) -> String {
    let mut tags: Vec<String> = e.tags.iter().map(|t| t.to_lowercase()).collect();
    tags.sort();
    tags.join(",")
}

/// "file2" sorts before "file10".
fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (mut ai, mut bi) = (a.chars().peekable(), b.chars().peekable());
    loop {
        match (ai.peek().copied(), bi.peek().copied()) {
            (None, None) => return Ordering::Equal,
            (None, _) => return Ordering::Less,
            (_, None) => return Ordering::Greater,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let mut nx = String::new();
                let mut ny = String::new();
                while let Some(c) = ai.peek().copied().filter(|c| c.is_ascii_digit()) {
                    nx.push(c);
                    ai.next();
                }
                while let Some(c) = bi.peek().copied().filter(|c| c.is_ascii_digit()) {
                    ny.push(c);
                    bi.next();
                }
                let (tx, ty) = (nx.trim_start_matches('0'), ny.trim_start_matches('0'));
                let ord = tx.len().cmp(&ty.len()).then_with(|| tx.cmp(ty));
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            (Some(x), Some(y)) => {
                if x != y {
                    return x.cmp(&y);
                }
                ai.next();
                bi.next();
            }
        }
    }
}

pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 { format!("{bytes} B") } else { format!("{value:.1} {}", UNITS[unit]) }
}

fn format_time(t: SystemTime) -> String {
    DateTime::<Local>::from(t).format("%Y-%m-%d %H:%M").to_string()
}

/// Listing date: either the full timestamp or a short relative phrase.
pub fn format_when(t: SystemTime, relative: bool) -> String {
    if !relative {
        return format_time(t);
    }
    let dt = DateTime::<Local>::from(t);
    let secs = Local::now().signed_duration_since(dt).num_seconds();
    if secs < 0 {
        return format_time(t);
    }
    if secs < 60 {
        "Just now".into()
    } else if secs < 3600 {
        format!("{} min ago", secs / 60)
    } else if secs < 86_400 {
        format!("{} h ago", secs / 3600)
    } else if secs < 172_800 {
        "Yesterday".into()
    } else if secs < 7 * 86_400 {
        format!("{} days ago", secs / 86_400)
    } else {
        format_time(t)
    }
}

/// File name as shown in listings. Hidden names that start with a dot keep the leading dot.
pub fn display_name(name: &str, is_dir: bool, show_ext: bool) -> String {
    if is_dir || show_ext {
        return name.to_string();
    }
    match name.rfind('.') {
        Some(i) if i > 0 => name[..i].to_string(),
        _ => name.to_string(),
    }
}

mod icons;
mod drives;
mod tools;
mod openwith;
pub(crate) use icons::*;
pub(crate) use drives::*;
pub(crate) use tools::*;
pub(crate) use openwith::*;

// ----------------------------------------------------------------------------------------------
// Tags (user.xdg.tags extended attribute)
// ----------------------------------------------------------------------------------------------

pub const TAG_PRESETS: [(&str, u32); 6] = [
    ("Red", 0xe5534b),
    ("Orange", 0xe5873b),
    ("Yellow", 0xe3b341),
    ("Green", 0x57ab5a),
    ("Blue", 0x539bf5),
    ("Purple", 0xb083f0),
];

pub fn tag_color(tag: &str) -> u32 {
    if let Some((_, color)) = TAG_PRESETS.iter().find(|(n, _)| n.eq_ignore_ascii_case(tag)) {
        return *color;
    }
    const PALETTE: [u32; 6] = [0x4c8dff, 0xd97757, 0x3aa6a0, 0xc084fc, 0xd4a017, 0x6b8f71];
    let hash = tag.bytes().fold(0u32, |h, b| h.wrapping_mul(33).wrapping_add(b as u32));
    PALETTE[hash as usize % PALETTE.len()]
}

pub fn valid_tag_name(name: &str) -> bool {
    let name = name.trim();
    !name.is_empty() && !name.contains(',') && !name.contains('/') && name.chars().count() <= 40
}

pub fn read_tags(path: &Path) -> Vec<SharedString> {
    match xattr::get(path, "user.xdg.tags") {
        Ok(Some(v)) => String::from_utf8_lossy(&v)
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| SharedString::from(s.to_string()))
            .collect(),
        _ => Vec::new(),
    }
}

pub fn read_rating(path: &Path) -> u8 {
    match xattr::get(path, "user.baloo.rating") {
        Ok(Some(v)) => String::from_utf8_lossy(&v).trim().parse::<u8>().unwrap_or(0).min(10),
        _ => 0,
    }
}

pub fn read_comment(path: &Path) -> SharedString {
    match xattr::get(path, "user.xdg.comment") {
        Ok(Some(v)) => {
            let text = String::from_utf8_lossy(&v).trim().to_string();
            if text.is_empty() { SharedString::default() } else { text.into() }
        }
        _ => SharedString::default(),
    }
}

pub fn toggle_tag(path: &Path, tag: &str) -> io::Result<()> {
    let mut tags: Vec<String> = read_tags(path).iter().map(|t| t.to_string()).collect();
    if let Some(i) = tags.iter().position(|t| t.eq_ignore_ascii_case(tag)) {
        tags.remove(i);
    } else {
        tags.push(tag.to_string());
    }
    if tags.is_empty() {
        match xattr::remove(path, "user.xdg.tags") {
            Ok(()) => Ok(()),
            Err(e) if e.raw_os_error() == Some(61) => Ok(()), // ENODATA: nothing to remove
            Err(e) => Err(e),
        }
    } else {
        xattr::set(path, "user.xdg.tags", tags.join(",").as_bytes())
    }
}


// ----------------------------------------------------------------------------------------------
// File operations
// ----------------------------------------------------------------------------------------------

pub fn unique_dest(dir: &Path, name: &str, is_dir: bool) -> PathBuf {
    unique_dest_os(dir, OsStr::new(name), is_dir)
}

pub fn unique_dest_os(dir: &Path, name: &OsStr, is_dir: bool) -> PathBuf {
    let first = dir.join(name);
    if fs::symlink_metadata(&first).is_err() {
        return first;
    }
    let p = Path::new(name);
    let stem = if is_dir {
        name.to_os_string()
    } else {
        p.file_stem().unwrap_or(name).to_os_string()
    };
    let ext = if is_dir {
        OsString::new()
    } else {
        p.extension().map(|e| {
            let mut s = OsString::from(".");
            s.push(e);
            s
        }).unwrap_or_default()
    };
    (2..)
        .map(|n| {
            let mut candidate = stem.clone();
            candidate.push(format!(" ({n})"));
            candidate.push(&ext);
            dir.join(candidate)
        })
        .find(|c| fs::symlink_metadata(c).is_err())
        .unwrap()
}

pub(crate) fn archive_extract_name(archive: &Path) -> OsString {
    let stem = archive.file_stem().unwrap_or_else(|| OsStr::new("archive"));
    let path = Path::new(stem);
    if path.extension().is_some_and(|ext| ext == "tar") {
        path.file_stem().unwrap_or(stem).to_os_string()
    } else {
        stem.to_os_string()
    }
}

pub(crate) fn cleanup_dir(path: &Path, prior: String) -> String {
    match fs::remove_dir_all(path) {
        Ok(()) => prior,
        Err(e) if e.kind() == io::ErrorKind::NotFound => prior,
        Err(e) => format!("{prior}; also couldn't remove {}: {e}", path.display()),
    }
}

pub(crate) fn cleanup_file(path: &Path, prior: String) -> String {
    match fs::remove_file(path) {
        Ok(()) => prior,
        Err(e) if e.kind() == io::ErrorKind::NotFound => prior,
        Err(e) => format!("{prior}; also couldn't remove {}: {e}", path.display()),
    }
}

/// True when `inner` is `outer` or sits inside it, after resolving symlinks.
fn folder_contains(outer: &Path, inner: &Path) -> bool {
    let outer_real = outer.canonicalize().unwrap_or_else(|_| outer.to_path_buf());
    let mut probe = inner.to_path_buf();
    loop {
        if let Ok(real) = probe.canonicalize() {
            return real == outer_real || real.starts_with(&outer_real);
        }
        if !probe.pop() {
            return inner.starts_with(outer);
        }
    }
}

fn unsupported_special(meta: &fs::Metadata) -> bool {
    let kind = meta.file_type();
    !(kind.is_file() || kind.is_dir() || kind.is_symlink())
}

pub fn copy_recursive(src: &Path, dst: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(src)?;
    if meta.file_type().is_symlink() {
        std::os::unix::fs::symlink(fs::read_link(src)?, dst)
    } else if meta.is_dir() {
        if folder_contains(src, dst) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "can't copy a folder into itself"));
        }
        fs::create_dir(dst)?;
        for e in fs::read_dir(src)? {
            let e = e?;
            copy_recursive(&e.path(), &dst.join(e.file_name()))?;
        }
        let _ = fs::set_permissions(dst, meta.permissions());
        Ok(())
    } else if meta.is_file() {
        fs::copy(src, dst).map(|_| ())
    } else {
        Err(io::Error::new(io::ErrorKind::InvalidInput, "can't copy this kind of file"))
    }
}

pub fn remove_all(path: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if meta.is_dir() { fs::remove_dir_all(path) } else { fs::remove_file(path) }
}

pub fn move_path(src: &Path, dst: &Path) -> io::Result<()> {
    match fs::rename(src, dst) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::CrossesDevices => {
            copy_recursive(src, dst)?;
            remove_all(src)
        }
        Err(e) => Err(e),
    }
}

pub struct Transfer {
    pub pairs: Vec<(PathBuf, PathBuf)>,
    /// Paths Undo should move back. A folder merge records each moved child, not the folder itself.
    pub moved: Vec<(PathBuf, PathBuf)>,
    /// Destinations that did not exist before this transfer. Undo removes only these,
    /// so a replace/merge cannot trash a folder that was already there.
    pub created: Vec<PathBuf>,
    /// Files that Replace moved out of the way. Undo puts them back.
    pub displaced: Vec<Displaced>,
    pub error: Option<String>,
    pub cancelled: bool,
}

/// A destination that Replace removed so the incoming item could take its place.
#[derive(Clone, Debug)]
pub enum Displaced {
    Trash { original: PathBuf, id: std::ffi::OsString },
    Aside { backup: PathBuf, original: PathBuf },
}

impl Displaced {
    fn original(&self) -> &Path {
        match self {
            Displaced::Trash { original, .. } => original,
            Displaced::Aside { original, .. } => original,
        }
    }
}

/// True when the path itself exists, including a symlink whose target is missing.
pub fn path_present(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

/// Names of `.trashinfo` files already in Trash. One snapshot covers a whole batch.
struct TrashIndex {
    known: HashSet<PathBuf>,
}

impl TrashIndex {
    fn snapshot() -> Self {
        let mut known = HashSet::new();
        for (info, _) in trash_info_places() {
            let Ok(entries) = fs::read_dir(&info) else { continue };
            for entry in entries.flatten() {
                known.insert(entry.path());
            }
        }
        Self { known }
    }

    /// The receipt created for `original`, matched by path rather than deletion time.
    fn take_new(&mut self, original: &Path) -> Option<OsString> {
        let id = self.probe(original).or_else(|| self.scan_new(original))?;
        self.known.insert(PathBuf::from(&id));
        Some(id)
    }

    fn probe(&self, original: &Path) -> Option<OsString> {
        let name = original.file_name()?;
        for (info, base) in trash_info_places() {
            if !info.is_dir() {
                continue;
            }
            for n in 1.. {
                let mut info_name = OsString::from(name);
                if n > 1 {
                    info_name.push(format!(".{n}"));
                }
                info_name.push(".trashinfo");
                let path = info.join(&info_name);
                if !path.is_file() {
                    break;
                }
                if self.known.contains(&path) {
                    continue;
                }
                if trashinfo_original(&path, &base).is_some_and(|found| found == original) {
                    return Some(path.into_os_string());
                }
            }
        }
        None
    }

    fn scan_new(&self, original: &Path) -> Option<OsString> {
        for (info, base) in trash_info_places() {
            let Ok(entries) = fs::read_dir(&info) else { continue };
            for entry in entries.flatten() {
                let path = entry.path();
                if self.known.contains(&path) {
                    continue;
                }
                if trashinfo_original(&path, &base).is_some_and(|found| found == original) {
                    return Some(path.into_os_string());
                }
            }
        }
        None
    }
}

fn current_uid() -> u32 {
    let Ok(status) = fs::read_to_string("/proc/self/status") else { return 0 };
    for line in status.lines() {
        let Some(rest) = line.strip_prefix("Uid:") else { continue };
        if let Some(uid) = rest.split_whitespace().next() {
            return uid.parse().unwrap_or(0);
        }
    }
    0
}

fn unescape_mount(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' {
            let digits: String = chars.by_ref().take(3).collect();
            if let Ok(byte) = u8::from_str_radix(&digits, 8) {
                out.push(byte as char);
                continue;
            }
            out.push('\\');
            out.push_str(&digits);
        } else {
            out.push(c);
        }
    }
    out
}

/// `(info directory, base for a relative Path=)`. Home Trash stores absolute paths.
fn trash_info_places() -> Vec<(PathBuf, PathBuf)> {
    let mut places = Vec::new();
    let home = trash_files_dir().parent().unwrap_or(Path::new("/")).to_path_buf();
    places.push((home.join("info"), PathBuf::new()));
    let uid = current_uid();
    if let Ok(text) = fs::read_to_string("/proc/self/mountinfo") {
        for line in text.lines() {
            let Some(mount) = line.split(' ').nth(4) else { continue };
            let mount = PathBuf::from(unescape_mount(mount));
            places.push((mount.join(".Trash").join(uid.to_string()).join("info"), mount.clone()));
            places.push((mount.join(format!(".Trash-{uid}")).join("info"), mount));
        }
    }
    places
}

fn trashinfo_original(info: &Path, base: &Path) -> Option<PathBuf> {
    let text = fs::read_to_string(info).ok()?;
    for line in text.lines() {
        let Some(value) = line.trim().strip_prefix("Path=") else { continue };
        let decoded = PathBuf::from(percent_decode(value.trim()));
        if decoded.is_absolute() || base.as_os_str().is_empty() {
            return Some(decoded);
        }
        return Some(base.join(decoded));
    }
    None
}

fn trash_paths(path: &Path) -> (PathBuf, PathBuf) {
    let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    (path.to_path_buf(), canonical)
}

fn displace_existing(path: &Path, displaced: &mut Vec<Displaced>, index: &mut TrashIndex) -> io::Result<()> {
    if !path_present(path) {
        return Ok(());
    }
    let (original, canonical) = trash_paths(path);
    if trash::delete(path).is_ok() {
        if let Some(id) = index.take_new(&canonical).or_else(|| index.take_new(&original)) {
            displaced.push(Displaced::Trash { original, id });
            return Ok(());
        }
    }
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let mut backup_name = OsString::from(".");
    backup_name.push(path.file_name().unwrap_or_else(|| OsStr::new("item")));
    backup_name.push(".kfiles-replaced");
    let backup = unique_dest_os(parent, &backup_name, false);
    fs::rename(path, &backup)?;
    displaced.push(Displaced::Aside { backup, original: path.to_path_buf() });
    Ok(())
}

fn trash_recording(path: &Path, index: &mut TrashIndex) -> Result<Option<Displaced>, String> {
    if !path_present(path) {
        return Ok(None);
    }
    let (original, canonical) = trash_paths(path);
    trash::delete(path).map_err(|e| e.to_string())?;
    let id = index.take_new(&canonical).or_else(|| index.take_new(&original)).ok_or_else(|| format!("Couldn't record the Trash entry for \"{}\"", path.display()))?;
    Ok(Some(Displaced::Trash { original, id }))
}

fn restore_one(item: &Displaced) -> Result<(), String> {
    let listed = match item {
        Displaced::Trash { .. } => Some(trash::os_limited::list().map_err(|e| e.to_string())?),
        Displaced::Aside { .. } => None,
    };
    restore_one_from(item, listed.as_deref())
}

fn restore_one_from(item: &Displaced, listed: Option<&[trash::TrashItem]>) -> Result<(), String> {
    match item {
        Displaced::Trash { original, id } => {
            let owned;
            let items = if let Some(listed) = listed {
                listed
            } else {
                owned = trash::os_limited::list().map_err(|e| e.to_string())?;
                &owned
            };
            let Some(found) = items.iter().find(|item| item.id == *id).cloned() else {
                if path_present(original) {
                    return Ok(());
                }
                return Err(format!("Couldn't find \"{}\" in the Trash", original.display()));
            };
            trash::os_limited::restore_all([found]).map_err(|e| e.to_string())
        }
        Displaced::Aside { backup, original } => {
            if path_present(original) && !path_present(backup) {
                return Ok(());
            }
            if path_present(original) {
                return Err(format!("\"{}\" already exists", original.display()));
            }
            fs::rename(backup, original).map_err(|e| e.to_string())
        }
    }
}

/// Removes the replacement that currently sits where a displaced file used to be.
fn clear_replacement(path: &Path, index: &mut TrashIndex) -> Result<Option<Displaced>, String> {
    if !path_present(path) {
        return Ok(None);
    }
    let (original, canonical) = trash_paths(path);
    if trash::delete(path).is_ok() {
        let id = index.take_new(&canonical).or_else(|| index.take_new(&original)).ok_or_else(|| format!("Couldn't record the Trash entry for \"{}\"", path.display()))?;
        return Ok(Some(Displaced::Trash { original, id }));
    }
    remove_all(path).map_err(|e| e.to_string())?;
    Ok(None)
}

/// Original path and the place the replaced file was moved to, for the transfer journal.
pub fn displaced_locations(items: &[Displaced]) -> Vec<(PathBuf, PathBuf)> {
    items
        .iter()
        .filter_map(|item| match item {
            Displaced::Aside { original, backup } => Some((original.clone(), backup.clone())),
            Displaced::Trash { original, id } => {
                trash_payload_path_from_id(id).map(|payload| (original.clone(), payload))
            }
        })
        .collect()
}

/// Puts journal-recorded replacements back after the copies that replaced them are gone.
pub fn restore_journal_displaced(pairs: &[(PathBuf, PathBuf)]) -> Result<(), String> {
    let listed = trash::os_limited::list().unwrap_or_default();
    for (original, backup) in pairs.iter().rev() {
        if path_present(original) || !path_present(backup) {
            continue;
        }
        if backup.starts_with(trash_files_dir()) || backup.to_string_lossy().contains("/Trash/files/") {
            if let Some(item) = listed.iter().find(|item| trash_payload_path(item).as_ref() == Some(backup)) {
                trash::os_limited::restore_all([item.clone()]).map_err(|e| e.to_string())?;
                continue;
            }
        }
        if let Some(parent) = original.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        fs::rename(backup, original).map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn restore_displaced(items: &[Displaced]) -> Result<(), String> {
    let listed = if items.iter().any(|item| matches!(item, Displaced::Trash { .. })) {
        Some(trash::os_limited::list().map_err(|e| e.to_string())?)
    } else {
        None
    };
    for item in items.iter().rev() {
        restore_one_from(item, listed.as_deref())?;
    }
    Ok(())
}

/// Puts back replaced items whose destination is empty again, after a failed transfer.
fn restore_missing_displaced(items: &[Displaced]) -> Result<(), String> {
    let listed = if items.iter().any(|item| matches!(item, Displaced::Trash { .. })) {
        Some(trash::os_limited::list().map_err(|e| e.to_string())?)
    } else {
        None
    };
    for item in items.iter().rev() {
        if !path_present(item.original()) {
            restore_one_from(item, listed.as_deref())?;
        }
    }
    Ok(())
}

/// Copies or moves `items` into `dest_dir`, auto-renaming on conflicts ("name (2)").
#[allow(dead_code)]
pub fn transfer(items: &[PathBuf], dest_dir: &Path, cut: bool) -> Transfer {
    transfer_with(items, dest_dir, cut, Conflict::KeepBoth, &OpProgress::default())
}

/// Shared between the worker thread and the UI so progress can be drawn, paused, and cancelled.
pub struct OpProgress {
    pub total: AtomicU64,
    pub done: AtomicU64,
    pub cancel: AtomicBool,
    pub pause: AtomicBool,
    pub current: Mutex<String>,
    pub verify: AtomicBool,
    pub journal: Mutex<Option<crate::journal::Journal>>,
    started: Instant,
    rate: Mutex<RateSample>,
}

struct RateSample {
    at: Instant,
    done: u64,
    bps: f64,
}

impl Default for OpProgress {
    fn default() -> Self {
        let now = Instant::now();
        Self {
            total: AtomicU64::new(0),
            done: AtomicU64::new(0),
            cancel: AtomicBool::new(false),
            pause: AtomicBool::new(false),
            current: Mutex::new(String::new()),
            verify: AtomicBool::new(false),
            journal: Mutex::new(None),
            started: now,
            rate: Mutex::new(RateSample { at: now, done: 0, bps: 0.0 }),
        }
    }
}

impl OpProgress {
    pub fn fraction(&self) -> f32 {
        let t = self.total.load(AtomicOrdering::Relaxed);
        if t == 0 { 0.0 } else { (self.done.load(AtomicOrdering::Relaxed) as f32 / t as f32).min(1.0) }
    }
    pub fn bytes(&self) -> (u64, u64) {
        (self.done.load(AtomicOrdering::Relaxed), self.total.load(AtomicOrdering::Relaxed))
    }
    /// Smoothed transfer rate in bytes per second. Zero until the copy has been running briefly.
    pub fn bytes_per_sec(&self) -> f64 {
        let done = self.done.load(AtomicOrdering::Relaxed);
        let now = Instant::now();
        let Ok(mut rate) = self.rate.lock() else { return 0.0 };
        let dt = now.duration_since(rate.at).as_secs_f64();
        if dt >= 0.25 {
            let instant = done.saturating_sub(rate.done) as f64 / dt;
            rate.bps = if rate.bps <= 0.0 { instant } else { rate.bps * 0.65 + instant * 0.35 };
            rate.at = now;
            rate.done = done;
        }
        if rate.bps > 0.0 {
            rate.bps
        } else {
            let elapsed = now.duration_since(self.started).as_secs_f64();
            if elapsed >= 0.2 && done > 0 { done as f64 / elapsed } else { 0.0 }
        }
    }
    /// Percent, bytes done, speed, time remaining, and the file currently being copied or moved.
    pub fn status_line(&self) -> String {
        let (done, total) = self.bytes();
        let current = self.current.lock().map(|c| c.clone()).unwrap_or_default();
        let mut line = if self.paused() {
            "Paused".to_string()
        } else {
            format!("{:.0}%", self.fraction() * 100.0)
        };
        if total > 0 {
            line.push_str(&format!("   {} / {}", format_size(done), format_size(total)));
        }
        let speed = self.bytes_per_sec();
        if !self.paused() && speed >= 1.0 {
            line.push_str(&format!("   {}/s", format_size(speed.round() as u64)));
            if total > done {
                let secs = ((total - done) as f64 / speed).ceil() as u64;
                line.push_str("   ");
                line.push_str(&format_eta(secs));
            }
        }
        if !current.is_empty() {
            line.push_str("   ");
            line.push_str(&current);
        }
        line
    }
    pub fn cancelled(&self) -> bool {
        self.cancel.load(AtomicOrdering::Relaxed)
    }
    pub fn paused(&self) -> bool {
        self.pause.load(AtomicOrdering::Relaxed)
    }
    pub fn set_paused(&self, on: bool) {
        self.pause.store(on, AtomicOrdering::Relaxed);
    }
    /// Blocks while the job is paused. Cancel still wins.
    pub fn wait_if_paused(&self) -> bool {
        while self.paused() && !self.cancelled() {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        self.cancelled()
    }
    fn add(&self, n: u64) {
        self.done.fetch_add(n, AtomicOrdering::Relaxed);
    }
}

fn format_eta(secs: u64) -> String {
    if secs < 60 {
        format!("{secs}s left")
    } else if secs < 3600 {
        format!("{}m {}s left", secs / 60, secs % 60)
    } else {
        format!("{}h {}m left", secs / 3600, (secs % 3600) / 60)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Conflict {
    KeepBoth,
    Replace,
    Skip,
    /// Replace a file only when the incoming copy is newer.
    Newer,
}

#[derive(Clone, Debug)]
pub struct MergeRow {
    pub name: String,
    pub kind: &'static str,
    pub src_size: String,
    pub dst_size: String,
    pub src_date: String,
    pub dst_date: String,
}

fn merge_kind(src: &Path, dst: &Path) -> &'static str {
    let src_meta = fs::symlink_metadata(src).ok();
    let dst_meta = fs::symlink_metadata(dst).ok();
    match (src_meta, dst_meta) {
        (_, None) => "New",
        (Some(src_meta), Some(dst_meta))
            if src_meta.is_file()
                && dst_meta.is_file()
                && src_meta.len() == dst_meta.len()
                && src_meta.modified().ok() == dst_meta.modified().ok() =>
        {
            "Identical"
        }
        _ => "Replace",
    }
}

fn push_merge_rows(src: &Path, dst: &Path, prefix: &str, rows: &mut Vec<MergeRow>) {
    if rows.len() >= 300 {
        return;
    }
    let name = if prefix.is_empty() {
        src.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    } else {
        format!("{prefix}/{}", src.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default())
    };
    let src_meta = fs::symlink_metadata(src).ok();
    let dst_meta = fs::symlink_metadata(dst).ok();
    rows.push(MergeRow {
        name: name.clone(),
        kind: merge_kind(src, dst),
        src_size: src_meta.as_ref().filter(|m| m.is_file()).map(|m| format_size(m.len())).unwrap_or_default(),
        dst_size: dst_meta.as_ref().filter(|m| m.is_file()).map(|m| format_size(m.len())).unwrap_or_else(|| "—".into()),
        src_date: src_meta.as_ref().and_then(|m| m.modified().ok()).map(format_time).unwrap_or_default(),
        dst_date: dst_meta.as_ref().and_then(|m| m.modified().ok()).map(format_time).unwrap_or_else(|| "—".into()),
    });
    let src_dir = src_meta.as_ref().is_some_and(|m| m.is_dir());
    let dst_dir = dst_meta.as_ref().is_some_and(|m| m.is_dir());
    if src_dir && (dst_dir || dst_meta.is_none()) {
        if let Ok(entries) = fs::read_dir(src) {
            for entry in entries.flatten() {
                push_merge_rows(&entry.path(), &dst.join(entry.file_name()), &name, rows);
            }
        }
    }
}

/// What a copy or move would add, replace, or leave identical in `dest`.
pub fn plan_merge(items: &[PathBuf], dest: &Path) -> Vec<MergeRow> {
    let mut rows = Vec::new();
    for item in items {
        let Some(name) = item.file_name() else { continue };
        push_merge_rows(item, &dest.join(name), "", &mut rows);
    }
    rows
}

/// Names from `items` that already exist in `dest` (and would clash).
pub fn find_conflicts(items: &[PathBuf], dest: &Path, cut: bool) -> Vec<String> {
    items
        .iter()
        .filter_map(|src| {
            let name = src.file_name()?;
            if cut && src.parent() == Some(dest) {
                return None;
            }
            fs::symlink_metadata(dest.join(name)).ok().map(|_| name.to_string_lossy().into_owned())
        })
        .collect()
}

fn cancelled_err() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "cancelled")
}

fn copy_file_chunked(src: &Path, dst: &Path, prog: &OpProgress) -> io::Result<()> {
    use std::io::{Read, Write};
    if prog.wait_if_paused() {
        return Err(cancelled_err());
    }
    let meta = fs::symlink_metadata(src)?;
    if !meta.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "can't copy this kind of file"));
    }
    // Write beside the destination and rename into place, so a cancel or crash never
    // truncates a file that was already there.
    let mut tmp_name = OsString::from(".");
    tmp_name.push(dst.file_name().unwrap_or_else(|| OsStr::new("file")));
    tmp_name.push(format!(".kfiles-partial-{}", std::process::id()));
    let tmp = dst.with_file_name(tmp_name);
    let result = (|| {
        let mut input = fs::File::open(src)?;
        let mut output = fs::File::create(&tmp)?;
        let mut buf = vec![0u8; 256 * 1024];
        loop {
            if prog.wait_if_paused() {
                return Err(cancelled_err());
            }
            let n = input.read(&mut buf)?;
            if n == 0 {
                break;
            }
            output.write_all(&buf[..n])?;
            prog.add(n as u64);
        }
        drop(output);
        if let Ok(m) = fs::metadata(src) {
            let _ = fs::set_permissions(&tmp, m.permissions());
            if let Ok(modified) = m.modified() {
                let _ = fs::File::options().write(true).open(&tmp).and_then(|f| f.set_modified(modified));
            }
        }
        if let Ok(names) = xattr::list(src) {
            for name in names {
                if let Ok(Some(val)) = xattr::get(src, &name) {
                    let _ = xattr::set(&tmp, &name, &val);
                }
            }
        }
        fs::rename(&tmp, dst)?;
        if prog.verify.load(AtomicOrdering::Relaxed) {
            let left = hash_one(src, "sha256").map_err(io::Error::other)?;
            let right = hash_one(dst, "sha256").map_err(io::Error::other)?;
            if left != right {
                fs::remove_file(dst).map_err(|e| io::Error::other(format!("copy verification failed; also couldn't remove the bad copy: {e}")))?;
                return Err(io::Error::other("copy verification failed"));
            }
        }
        Ok(())
    })();
    if result.is_err() {
        if let Err(e) = fs::remove_file(&tmp) {
            if e.kind() != io::ErrorKind::NotFound {
                return Err(io::Error::other(format!("{}; also couldn't remove the partial copy: {e}", result.unwrap_err())));
            }
        }
    }
    result
}

fn source_is_newer(src: &Path, dst: &Path) -> bool {
    let src_time = fs::metadata(src).and_then(|m| m.modified()).ok();
    let dst_time = fs::metadata(dst).and_then(|m| m.modified()).ok();
    match (src_time, dst_time) {
        (Some(src_time), Some(dst_time)) => src_time > dst_time,
        _ => true,
    }
}

fn child_policy(policy: Conflict, src: &Path, dst: &Path) -> Option<Conflict> {
    if !path_present(dst) {
        return Some(policy);
    }
    match policy {
        Conflict::Replace => Some(Conflict::Replace),
        Conflict::Newer if source_is_newer(src, dst) => Some(Conflict::Replace),
        Conflict::Newer | Conflict::Skip => None,
        Conflict::KeepBoth => Some(Conflict::KeepBoth),
    }
}

/// Copies `src` to exactly `dst`. Replace overwrites existing files and merges folders.
fn copy_with(src: &Path, dst: &Path, policy: Conflict, prog: &OpProgress, displaced: &mut Vec<Displaced>, created: &mut Vec<PathBuf>, index: &mut TrashIndex) -> io::Result<()> {
    if prog.wait_if_paused() {
        return Err(cancelled_err());
    }
    let meta = fs::symlink_metadata(src)?;
    if unsupported_special(&meta) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "can't copy this kind of file"));
    }
    let dst_existed = path_present(dst);
    if dst_existed && child_policy(policy, src, dst).is_none() && !meta.is_dir() {
        return Ok(());
    }
    let replace = matches!(child_policy(policy, src, dst), Some(Conflict::Replace));
    if meta.file_type().is_symlink() {
        if replace && dst_existed {
            displace_existing(dst, displaced, index)?;
        }
        std::os::unix::fs::symlink(fs::read_link(src)?, dst)?;
        if !dst_existed {
            created.push(dst.to_path_buf());
        }
        return Ok(());
    }
    if meta.is_dir() {
        if folder_contains(src, dst) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "can't copy a folder into itself"));
        }
        let merging = fs::symlink_metadata(dst).map(|m| m.is_dir()).unwrap_or(false);
        match fs::symlink_metadata(dst) {
            Ok(m) if m.is_dir() => {} // merge into the existing folder
            Ok(_) => {
                if replace {
                    displace_existing(dst, displaced, index)?;
                } else {
                    remove_all(dst)?;
                }
                fs::create_dir(dst)?;
            }
            Err(_) => fs::create_dir(dst)?,
        }
        for e in fs::read_dir(src)? {
            let e = e?;
            let child_dst = dst.join(e.file_name());
            if child_policy(policy, &e.path(), &child_dst).is_none() {
                continue;
            }
            copy_with(&e.path(), &child_dst, policy, prog, displaced, created, index)?;
        }
        let _ = fs::set_permissions(dst, meta.permissions());
        if !merging && !dst_existed {
            created.push(dst.to_path_buf());
        }
        return Ok(());
    }
    if replace && dst_existed {
        displace_existing(dst, displaced, index)?;
    }
    copy_file_chunked(src, dst, prog)?;
    if !dst_existed {
        created.push(dst.to_path_buf());
    }
    Ok(())
}

fn move_one(src: &Path, dst: &Path, prog: &OpProgress, displaced: &mut Vec<Displaced>, created: &mut Vec<PathBuf>, index: &mut TrashIndex) -> io::Result<()> {
    match fs::rename(src, dst) {
        Ok(()) => {
            prog.add(total_size(&[dst.to_path_buf()]).0);
            Ok(())
        }
        Err(e) if e.kind() == io::ErrorKind::CrossesDevices => {
            copy_with(src, dst, Conflict::KeepBoth, prog, displaced, created, index)?;
            remove_all(src)
        }
        Err(e) => Err(e),
    }
}

fn merge_move_dir(src: &Path, dst: &Path, policy: Conflict, prog: &OpProgress, displaced: &mut Vec<Displaced>, moved: &mut Vec<(PathBuf, PathBuf)>, index: &mut TrashIndex) -> io::Result<()> {
    for e in fs::read_dir(src)? {
        let e = e?;
        let child_src = e.path();
        let child_dst = dst.join(e.file_name());
        let src_dir = fs::symlink_metadata(&child_src).map(|m| m.is_dir()).unwrap_or(false);
        let dst_dir = fs::symlink_metadata(&child_dst).map(|m| m.is_dir()).unwrap_or(false);
        if path_present(&child_dst) && src_dir && dst_dir {
            merge_move_dir(&child_src, &child_dst, policy, prog, displaced, moved, index)?;
            continue;
        }
        if path_present(&child_dst) {
            match child_policy(policy, &child_src, &child_dst) {
                None => continue,
                Some(Conflict::Replace) => displace_existing(&child_dst, displaced, index)?,
                Some(_) => {
                    return Err(io::Error::new(io::ErrorKind::AlreadyExists, "destination exists"));
                }
            }
        }
        let mut created = Vec::new();
        move_one(&child_src, &child_dst, prog, displaced, &mut created, index)?;
        moved.push((child_src, child_dst));
    }
    if fs::read_dir(src)?.next().is_none() {
        fs::remove_dir(src)?;
    }
    Ok(())
}

fn move_with(src: &Path, dst: &Path, policy: Conflict, prog: &OpProgress, displaced: &mut Vec<Displaced>, moved: &mut Vec<(PathBuf, PathBuf)>, index: &mut TrashIndex) -> io::Result<()> {
    let mut dst_exists = path_present(dst);
    let src_is_dir = fs::symlink_metadata(src).map(|m| m.is_dir()).unwrap_or(false);
    let dst_is_dir = fs::symlink_metadata(dst).map(|m| m.is_dir()).unwrap_or(false);
    if src_is_dir && dst_exists && dst_is_dir {
        if folder_contains(src, dst) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "can't move a folder into itself"));
        }
        return merge_move_dir(src, dst, policy, prog, displaced, moved, index);
    }
    let replace = matches!(child_policy(policy, src, dst), Some(Conflict::Replace));
    // Move the old file aside before rename, which would otherwise overwrite it with no undo.
    if replace && dst_exists {
        displace_existing(dst, displaced, index)?;
        dst_exists = false;
    }
    let mut created = Vec::new();
    if dst_exists {
        copy_with(src, dst, policy, prog, displaced, &mut created, index)?;
        remove_all(src)?;
    } else {
        move_one(src, dst, prog, displaced, &mut created, index)?;
    }
    moved.push((src.to_path_buf(), dst.to_path_buf()));
    Ok(())
}

/// Copies or moves `items` into `dest_dir` honouring a conflict policy, reporting progress and
/// stopping early when `prog.cancel` is set.
pub fn transfer_with(items: &[PathBuf], dest_dir: &Path, cut: bool, policy: Conflict, prog: &OpProgress) -> Transfer {
    let total: u64 = items.iter().map(|p| total_size(std::slice::from_ref(p)).0).sum();
    prog.total.store(total, AtomicOrdering::Relaxed);
    let mut pairs = Vec::new();
    let mut moved = Vec::new();
    let mut created = Vec::new();
    let mut displaced = Vec::new();
    let mut index = TrashIndex::snapshot();
    for src in items {
        if prog.wait_if_paused() {
            if let Err(e) = restore_missing_displaced(&displaced) {
                return Transfer { pairs, moved, created, displaced, error: Some(e), cancelled: true };
            }
            return Transfer { pairs, moved, created, displaced, error: None, cancelled: true };
        }
        let Some(os_name) = src.file_name().map(|n| n.to_os_string()) else { continue };
        let name = os_name.to_string_lossy().into_owned();
        if cut && src.parent() == Some(dest_dir) {
            continue;
        }
        let is_dir = fs::symlink_metadata(src).map(|m| m.is_dir()).unwrap_or(false);
        if is_dir && folder_contains(src, dest_dir) {
            if let Err(e) = restore_missing_displaced(&displaced) {
                return Transfer { pairs, moved, created, displaced, error: Some(e), cancelled: false };
            }
            let verb = if cut { "move" } else { "copy" };
            return Transfer { pairs, moved, created, displaced, error: Some(format!("Can't {verb} \"{name}\" into itself")), cancelled: false };
        }
        let target = dest_dir.join(&os_name);
        let exists = fs::symlink_metadata(&target).is_ok();
        let (dst, item_policy) = if exists {
            match policy {
                Conflict::KeepBoth => (unique_dest_os(dest_dir, &os_name, is_dir), Conflict::KeepBoth),
                Conflict::Replace => (target, Conflict::Replace),
                Conflict::Newer => (target, Conflict::Newer),
                Conflict::Skip => {
                    prog.add(total_size(std::slice::from_ref(src)).0);
                    continue;
                }
            }
        } else {
            (target, Conflict::KeepBoth)
        };
        if dst == *src {
            continue;
        }
        if let Ok(mut c) = prog.current.lock() {
            *c = name.clone();
        }
        let moved_before = moved.len();
        let created_before = created.len();
        let displaced_before = displaced.len();
        let res = if cut {
            move_with(src, &dst, item_policy, prog, &mut displaced, &mut moved, &mut index)
        } else {
            copy_with(src, &dst, item_policy, prog, &mut displaced, &mut created, &mut index)
        };
        match res {
            Ok(()) => {
                if let Ok(mut journal) = prog.journal.lock() {
                    if let Some(journal) = journal.as_mut() {
                        if let Err(e) = journal.record_item(src, &dst, &moved[moved_before..], &created[created_before..], &displaced_locations(&displaced[displaced_before..])) {
                            return Transfer { pairs, moved, created, displaced, error: Some(e), cancelled: false };
                        }
                    }
                }
                pairs.push((src.clone(), dst));
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {
                if let Err(restore) = restore_missing_displaced(&displaced) {
                    return Transfer { pairs, moved, created, displaced, error: Some(restore), cancelled: true };
                }
                return Transfer { pairs, moved, created, displaced, error: None, cancelled: true };
            }
            Err(e) => {
                if let Err(restore) = restore_missing_displaced(&displaced) {
                    return Transfer { pairs, moved, created, displaced, error: Some(format!("\"{name}\": {e}; {restore}")), cancelled: false };
                }
                return Transfer { pairs, moved, created, displaced, error: Some(format!("\"{name}\": {e}")), cancelled: false };
            }
        }
    }
    Transfer { pairs, moved, created, displaced, error: None, cancelled: false }
}

#[derive(Clone, Debug)]
pub enum Undo {
    Rename { from: PathBuf, to: PathBuf },
    Moved(Vec<(PathBuf, PathBuf)>),
    MovedOver { pairs: Vec<(PathBuf, PathBuf)>, displaced: Vec<Displaced> },
    Copied(Vec<PathBuf>),
    /// Copy after Undo: `trashed` is the exact Trash entry for each copied path.
    CopiedBack { paths: Vec<PathBuf>, trashed: Vec<Displaced> },
    CopiedOver { created: Vec<PathBuf>, displaced: Vec<Displaced> },
    /// Replace-copy after Undo: `trashed` holds the replacements Undo moved to Trash.
    CopiedOverBack { created: Vec<PathBuf>, displaced: Vec<Displaced>, trashed: Vec<Displaced> },
    Created(PathBuf),
    CreatedBack { path: PathBuf, trashed: Displaced },
    Trashed(Vec<PathBuf>),
    Renames(Vec<(PathBuf, PathBuf)>),
}

fn undo_rename(from: &Path, to: &Path) -> Result<(), String> {
    if path_present(from) && !path_present(to) {
        return Ok(());
    }
    if path_present(from) {
        return Err(format!("\"{}\" already exists", from.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| from.display().to_string())));
    }
    fs::rename(to, from).map_err(|e| e.to_string())
}

fn undo_move(pairs: &[(PathBuf, PathBuf)], displaced: &[Displaced]) -> Result<(), String> {
    for (src, dst) in pairs.iter().rev() {
        if path_present(src) && !path_present(dst) {
            continue;
        }
        if path_present(src) {
            return Err(format!("\"{}\" already exists", src.display()));
        }
        if let Some(parent) = src.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        move_path(dst, src).map_err(|e| e.to_string())?;
    }
    restore_displaced(displaced)
}

fn undo_copy(paths: &[PathBuf], displaced: &[Displaced]) -> Result<Vec<Displaced>, String> {
    // The replacement is still sitting on the old path. Move it away before the
    // displaced original is restored, otherwise restore would refuse or collide.
    let mut trashed = Vec::new();
    let mut index = TrashIndex::snapshot();
    for item in displaced {
        if let Some(entry) = clear_replacement(item.original(), &mut index)? {
            trashed.push(entry);
        }
    }
    // Trash deepest paths first so a created folder is not removed before its children
    // have already been listed. Missing paths were already undone.
    let mut paths = paths.to_vec();
    paths.sort_by_key(|p| std::cmp::Reverse(p.components().count()));
    for p in &paths {
        if let Some(entry) = trash_recording(p, &mut index)? {
            trashed.push(entry);
        }
    }
    restore_displaced(displaced)?;
    Ok(trashed)
}

fn restore_recorded(trashed: &[Displaced]) -> Result<(), String> {
    if trashed.is_empty() {
        return Err("Couldn't find the item in the Trash".into());
    }
    restore_displaced(trashed)
}

fn redo_rename(from: &Path, to: &Path) -> Result<(), String> {
    if path_present(to) {
        return Err(format!("\"{}\" already exists", to.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| to.display().to_string())));
    }
    fs::rename(from, to).map_err(|e| e.to_string())
}

/// Re-applies an action that Undo reversed. Replace operations get fresh displaced records
/// so a later Undo can put the overwritten files back again.
pub fn perform_redo(u: Undo) -> Result<(Undo, String), String> {
    match u {
        Undo::Rename { from, to } => {
            redo_rename(&from, &to)?;
            Ok((Undo::Rename { from, to }, "Redid rename".into()))
        }
        Undo::Renames(pairs) => {
            for (from, to) in &pairs {
                redo_rename(from, to)?;
            }
            Ok((Undo::Renames(pairs), "Redid rename".into()))
        }
        Undo::Moved(pairs) => {
            for (src, dst) in &pairs {
                if path_present(dst) {
                    return Err(format!("\"{}\" already exists", dst.display()));
                }
                move_path(src, dst).map_err(|e| e.to_string())?;
            }
            Ok((Undo::Moved(pairs), "Redid move".into()))
        }
        Undo::MovedOver { pairs, .. } => {
            let mut displaced = Vec::new();
            let mut moved = Vec::new();
            let mut index = TrashIndex::snapshot();
            let prog = OpProgress::default();
            for (src, dst) in &pairs {
                if let Some(parent) = dst.parent() {
                    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                }
                move_with(src, dst, Conflict::Replace, &prog, &mut displaced, &mut moved, &mut index).map_err(|e| e.to_string())?;
            }
            Ok((Undo::MovedOver { pairs: moved, displaced }, "Redid move".into()))
        }
        Undo::Copied(paths) => {
            restore_from_trash(&paths)?;
            Ok((Undo::Copied(paths), "Redid copy".into()))
        }
        Undo::CopiedBack { paths, trashed } => {
            restore_recorded(&trashed)?;
            Ok((Undo::Copied(paths), "Redid copy".into()))
        }
        Undo::CopiedOver { created, displaced: previous } => {
            redo_copied_over(created, previous, None)
        }
        Undo::CopiedOverBack { created, displaced: previous, trashed } => {
            redo_copied_over(created, previous, Some(&trashed))
        }
        Undo::Created(p) => {
            restore_from_trash(std::slice::from_ref(&p))?;
            Ok((Undo::Created(p), "Redid create".into()))
        }
        Undo::CreatedBack { path, trashed } => {
            restore_one(&trashed)?;
            Ok((Undo::Created(path), "Redid create".into()))
        }
        Undo::Trashed(paths) => {
            for p in &paths {
                if path_present(p) {
                    trash::delete(p).map_err(|e| e.to_string())?;
                }
            }
            Ok((Undo::Trashed(paths), "Moved to Trash".into()))
        }
    }
}

fn redo_copied_over(created: Vec<PathBuf>, previous: Vec<Displaced>, trashed: Option<&[Displaced]>) -> Result<(Undo, String), String> {
    let mut paths = created.clone();
    for item in &previous {
        let original = item.original().to_path_buf();
        if !paths.iter().any(|p| p == &original) {
            paths.push(original);
        }
    }
    if paths.is_empty() {
        return Err("Couldn't find the item in the Trash".into());
    }
    let mut displaced = Vec::new();
    let mut index = TrashIndex::snapshot();
    for p in &paths {
        if path_present(p) {
            displace_existing(p, &mut displaced, &mut index).map_err(|e| e.to_string())?;
        }
    }
    if let Some(trashed) = trashed {
        restore_recorded(trashed)?;
    } else {
        restore_from_trash(&paths)?;
    }
    Ok((Undo::CopiedOver { created: paths, displaced }, "Redid copy".into()))
}

/// Case-insensitive name match. `*` and `?` are wildcards; otherwise the pattern is a substring.
pub fn name_matches(pattern: &str, name: &str) -> bool {
    let pattern = pattern.trim();
    if pattern.is_empty() {
        return false;
    }
    let pat = pattern.to_lowercase();
    let text = name.to_lowercase();
    if !pat.contains('*') && !pat.contains('?') {
        return text.contains(&pat);
    }
    glob_match(pat.as_bytes(), text.as_bytes())
}

fn glob_match(pat: &[u8], text: &[u8]) -> bool {
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star, mut star_text) = (None, 0usize);
    while ti < text.len() {
        if pi < pat.len() && (pat[pi] == b'?' || pat[pi] == text[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < pat.len() && pat[pi] == b'*' {
            star = Some(pi);
            star_text = ti;
            pi += 1;
        } else if let Some(sp) = star {
            pi = sp + 1;
            star_text += 1;
            ti = star_text;
        } else {
            return false;
        }
    }
    while pi < pat.len() && pat[pi] == b'*' {
        pi += 1;
    }
    pi == pat.len()
}

/// True when both paths live on the same mounted filesystem.
pub fn same_device(a: &Path, b: &Path) -> bool {
    match (fs::metadata(a), fs::metadata(b)) {
        (Ok(x), Ok(y)) => x.dev() == y.dev(),
        _ => false,
    }
}

/// Bytes still needed and free bytes when a copy (or a cross-device move) would not fit.
pub fn copy_space_shortfall(items: &[PathBuf], dest: &Path, cut: bool) -> Option<(u64, u64)> {
    if cut && items.iter().all(|p| same_device(p, dest)) {
        return None;
    }
    let need = total_size(items).0;
    let free = free_space(dest)?.0;
    (need > free).then_some((need, free))
}

pub fn perform_undo(u: Undo) -> Result<(Undo, String), String> {
    match u {
        Undo::Rename { from, to } => {
            undo_rename(&from, &to)?;
            Ok((Undo::Rename { from, to }, "Undid rename".into()))
        }
        Undo::Renames(pairs) => {
            for (from, to) in pairs.iter().rev() {
                undo_rename(from, to)?;
            }
            Ok((Undo::Renames(pairs), "Undid rename".into()))
        }
        Undo::Moved(pairs) => {
            undo_move(&pairs, &[])?;
            Ok((Undo::Moved(pairs), "Undid move".into()))
        }
        Undo::MovedOver { pairs, displaced } => {
            undo_move(&pairs, &displaced)?;
            Ok((Undo::MovedOver { pairs, displaced }, "Undid move".into()))
        }
        Undo::Copied(paths) => {
            let trashed = undo_copy(&paths, &[])?;
            Ok((Undo::CopiedBack { paths, trashed }, "Undid copy".into()))
        }
        Undo::CopiedBack { paths, trashed } => {
            let trashed_now = undo_copy(&paths, &[])?;
            let trashed = if trashed_now.is_empty() { trashed } else { trashed_now };
            Ok((Undo::CopiedBack { paths, trashed }, "Undid copy".into()))
        }
        Undo::CopiedOver { created, displaced } => {
            let trashed = undo_copy(&created, &displaced)?;
            Ok((Undo::CopiedOverBack { created, displaced, trashed }, "Undid copy".into()))
        }
        Undo::CopiedOverBack { created, displaced, trashed } => {
            let trashed_now = undo_copy(&created, &displaced)?;
            let trashed = if trashed_now.is_empty() { trashed } else { trashed_now };
            Ok((Undo::CopiedOverBack { created, displaced, trashed }, "Undid copy".into()))
        }
        Undo::Created(p) => {
            let mut index = TrashIndex::snapshot();
            let trashed = trash_recording(&p, &mut index)?.ok_or_else(|| format!("Couldn't find \"{}\"", p.display()))?;
            Ok((Undo::CreatedBack { path: p, trashed }, "Undid create".into()))
        }
        Undo::CreatedBack { path, trashed } => {
            let mut index = TrashIndex::snapshot();
            let trashed = trash_recording(&path, &mut index)?.unwrap_or(trashed);
            Ok((Undo::CreatedBack { path, trashed }, "Undid create".into()))
        }
        Undo::Trashed(paths) => {
            restore_from_trash(&paths)?;
            Ok((Undo::Trashed(paths), "Restored from Trash".into()))
        }
    }
}

/// Restores files whose original location is in `originals` (newest trash entry wins).
pub fn restore_from_trash(originals: &[PathBuf]) -> Result<(), String> {
    let items = trash::os_limited::list().map_err(|e| e.to_string())?;
    let mut chosen = Vec::new();
    for o in originals {
        if let Some(item) = items.iter().filter(|i| i.original_path() == *o).max_by_key(|i| i.time_deleted) {
            chosen.push(item.clone());
        }
    }
    if chosen.is_empty() {
        return Err("Couldn't find the item in the Trash".into());
    }
    trash::os_limited::restore_all(chosen).map_err(|e| e.to_string())
}

fn trash_payload_path_from_id(id: &OsString) -> Option<PathBuf> {
    let id = PathBuf::from(id);
    let info_name = id.file_name()?.to_string_lossy();
    let file_name = info_name.strip_suffix(".trashinfo").unwrap_or(info_name.as_ref());
    let trash_root = id.parent()?.parent()?;
    Some(trash_root.join("files").join(file_name))
}

fn trash_payload_path(item: &trash::TrashItem) -> Option<PathBuf> {
    let id = PathBuf::from(&item.id);
    let info_name = id.file_name()?.to_string_lossy();
    let file_name = info_name.strip_suffix(".trashinfo").unwrap_or(info_name.as_ref());
    let trash_root = id.parent()?.parent()?;
    Some(trash_root.join("files").join(file_name))
}

fn trash_item_for_path(items: &[trash::TrashItem], path: &Path) -> Option<trash::TrashItem> {
    items.iter().find(|item| {
        trash_payload_path(item).is_some_and(|payload| path == payload || path.starts_with(&payload))
    }).cloned()
}

/// Every Trash item, including trash folders on other drives.
pub fn list_trash() -> Vec<Entry> {
    let Ok(items) = trash::os_limited::list() else { return Vec::new() };
    let mut entries = Vec::new();
    for item in items {
        let Some(path) = trash_payload_path(&item) else { continue };
        if !path_present(&path) {
            continue;
        }
        let meta = fs::symlink_metadata(&path).ok();
        let is_symlink = meta.as_ref().is_some_and(|m| m.file_type().is_symlink());
        let mut entry = make_entry(path, meta, is_symlink, false);
        entry.trash_id = Some(PathBuf::from(&item.id));
        entry.origin = item.original_parent.display().to_string().into();
        if item.time_deleted > 0 {
            let deleted = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(item.time_deleted as u64);
            entry.deleted = Some(deleted);
            entry.modified = Some(deleted);
            entry.date_text = format_time(deleted).into();
        }
        entries.push(entry);
    }
    entries
}

pub fn restore_trash_ids(ids: &[PathBuf]) -> Result<Vec<PathBuf>, String> {
    let items = trash::os_limited::list().map_err(|e| e.to_string())?;
    let mut chosen = Vec::new();
    let mut originals = Vec::new();
    for id in ids {
        if let Some(item) = items.iter().find(|item| Path::new(&item.id) == id.as_path()) {
            originals.push(item.original_path());
            chosen.push(item.clone());
        }
    }
    if chosen.is_empty() {
        return Err("Nothing to restore".into());
    }
    trash::os_limited::restore_all(chosen).map_err(|e| e.to_string())?;
    Ok(originals)
}

/// Restores the trash entries that contain the selected Trash paths.
pub fn restore_trash_paths(paths: &[PathBuf]) -> Result<(), String> {
    let items = trash::os_limited::list().map_err(|e| e.to_string())?;
    let mut chosen = Vec::new();
    for path in paths {
        if let Some(item) = trash_item_for_path(&items, path) {
            if !chosen.iter().any(|seen: &trash::TrashItem| seen.id == item.id) {
                chosen.push(item);
            }
        }
    }
    if chosen.is_empty() {
        return Err("Nothing to restore".into());
    }
    trash::os_limited::restore_all(chosen).map_err(|e| e.to_string())
}

/// Deletes paths for good. Items inside Trash are purged with their .trashinfo records.
pub fn delete_permanently(paths: &[PathBuf]) -> Result<(), String> {
    let items = trash::os_limited::list().map_err(|e| e.to_string())?;
    let mut purge = Vec::new();
    for path in paths {
        if let Some(item) = trash_item_for_path(&items, path) {
            let payload = trash_payload_path(&item);
            if payload.as_ref() == Some(path) {
                if !purge.iter().any(|seen: &trash::TrashItem| seen.id == item.id) {
                    purge.push(item);
                }
                continue;
            }
        }
        remove_all(path).map_err(|e| e.to_string())?;
    }
    if !purge.is_empty() {
        trash::os_limited::purge_all(purge).map_err(|e| e.to_string())?;
    }
    Ok(())
}

pub fn empty_trash() -> Result<(), String> {
    let items = trash::os_limited::list().map_err(|e| e.to_string())?;
    trash::os_limited::purge_all(items).map_err(|e| e.to_string())
}

// ----------------------------------------------------------------------------------------------
// Search
// ----------------------------------------------------------------------------------------------

#[derive(Clone)]
pub enum SearchKind {
    Name(String),
    Tag(String),
    Content(String),
}

pub fn group_label(e: &Entry, group: crate::model::GroupBy) -> String {
    use crate::model::GroupBy;
    match group {
        GroupBy::None => String::new(),
        GroupBy::Name => e
            .lname
            .chars()
            .next()
            .map(|c| {
                if c.is_ascii_alphabetic() {
                    c.to_ascii_uppercase().to_string()
                } else {
                    "#".into()
                }
            })
            .unwrap_or_else(|| "#".into()),
        GroupBy::Kind => {
            if e.is_dir {
                "Folders".into()
            } else {
                e.kind.to_string()
            }
        }
        GroupBy::Size => {
            if e.is_dir {
                "Folders".into()
            } else if e.size == 0 {
                "Empty".into()
            } else if e.size < 100 * 1024 {
                "Small".into()
            } else if e.size < 10 * 1024 * 1024 {
                "Medium".into()
            } else if e.size < 100 * 1024 * 1024 {
                "Large".into()
            } else {
                "Huge".into()
            }
        }
        GroupBy::Modified => {
            let Some(t) = e.modified else { return "Unknown date".into() };
            let days = SystemTime::now().duration_since(t).map(|d| d.as_secs() / 86400).unwrap_or(0);
            match days {
                0 => "Today".into(),
                1 => "Yesterday".into(),
                2..=7 => "Earlier this week".into(),
                8..=31 => "Earlier this month".into(),
                32..=365 => "Earlier this year".into(),
                _ => "Older".into(),
            }
        }
    }
}

pub fn expand_rename(pattern: &str, path: &Path, n: usize) -> String {
    let name = path.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| name.clone());
    let ext = path.extension().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let date = fs::metadata(path)
        .ok()
        .and_then(|m| m.modified().ok())
        .map(|t| DateTime::<Local>::from(t).format("%Y-%m-%d").to_string())
        .unwrap_or_default();
    let mut out = pattern.to_string();
    out = out.replace("{name}", &name);
    out = out.replace("{stem}", &stem);
    out = out.replace("{ext}", &ext);
    out = out.replace("{date}", &date);
    // {n} and {n:02} / {n:03}
    while let Some(start) = out.find("{n") {
        let Some(end) = out[start..].find('}') else { break };
        let token = &out[start + 1..start + end];
        let width = token.strip_prefix("n:").and_then(|w| w.parse::<usize>().ok()).unwrap_or(0);
        let num = if width > 0 { format!("{n:0width$}") } else { n.to_string() };
        out.replace_range(start..start + end + 1, &num);
    }
    out
}

pub fn bulk_rename(paths: &[PathBuf], pattern: &str) -> Result<Vec<(PathBuf, PathBuf)>, String> {
    let mut planned = Vec::new();
    for (i, path) in paths.iter().enumerate() {
        let parent = path.parent().ok_or("can't rename this item")?;
        let new_name = expand_rename(pattern, path, i + 1);
        if new_name.is_empty() || new_name.contains('/') {
            return Err(format!("\"{new_name}\" isn't a valid name"));
        }
        planned.push((path.clone(), parent.join(&new_name)));
    }
    // A selected file that keeps its name still occupies that name. Treating every
    // selected path as free let `{stem}.txt` rename notes.md onto notes.txt.
    let staying: std::collections::HashSet<PathBuf> =
        planned.iter().filter(|(from, to)| from == to).map(|(from, _)| from.clone()).collect();
    let sources: std::collections::HashSet<PathBuf> = paths.iter().cloned().collect();
    let mut used = std::collections::HashSet::new();
    for (path, dest) in &planned {
        if !used.insert(dest.clone()) {
            let name = dest.file_name().map(|n| n.to_string_lossy()).unwrap_or_default();
            return Err(format!("\"{name}\" already exists"));
        }
        if dest == path {
            continue;
        }
        let occupied = path_present(dest) && (!sources.contains(dest) || staying.contains(dest));
        if occupied {
            let name = dest.file_name().map(|n| n.to_string_lossy()).unwrap_or_default();
            return Err(format!("\"{name}\" already exists"));
        }
    }
    let mut staged: Vec<(PathBuf, PathBuf, PathBuf)> = Vec::new();
    for (i, (from, to)) in planned.iter().enumerate() {
        if from == to {
            continue;
        }
        let parent = from.parent().ok_or("can't rename this item")?;
        let tmp = unique_dest(parent, &format!(".kfiles-rename-{i}"), false);
        if let Err(e) = fs::rename(from, &tmp) {
            for (orig, staged_path, _) in staged.iter().rev() {
                fs::rename(staged_path, orig).map_err(|e| format!("Couldn't restore {} after a failed rename: {e}", orig.display()))?;
            }
            return Err(format!("Couldn't rename {}: {e}", from.display()));
        }
        staged.push((from.clone(), tmp, to.clone()));
    }
    let mut done = Vec::new();
    for (from, tmp, to) in &staged {
        if let Err(e) = fs::rename(tmp, to) {
            fs::rename(tmp, from).map_err(|restore| format!("Couldn't rename {}: {e}; also couldn't restore the original: {restore}", from.display()))?;
            for (orig, staged_path, dest) in staged.iter().rev() {
                if dest == to {
                    continue;
                }
                if path_present(dest) {
                    fs::rename(dest, orig).map_err(|e| format!("Couldn't restore {}: {e}", orig.display()))?;
                } else if path_present(staged_path) {
                    fs::rename(staged_path, orig).map_err(|e| format!("Couldn't restore {}: {e}", orig.display()))?;
                }
            }
            return Err(format!("Couldn't rename {}: {e}", from.display()));
        }
        done.push((from.clone(), to.clone()));
    }
    Ok(done)
}

fn file_contains(path: &Path, needle: &str) -> bool {
    let Ok(meta) = fs::metadata(path) else { return false };
    if !meta.is_file() || meta.len() == 0 || meta.len() > 2 * 1024 * 1024 {
        return false;
    }
    let Ok(mut f) = fs::File::open(path) else { return false };
    let mut buf = vec![0u8; meta.len() as usize];
    if f.read_exact(&mut buf).is_err() {
        return false;
    }
    if buf.contains(&0) {
        return false;
    }
    String::from_utf8_lossy(&buf).to_lowercase().contains(needle)
}

pub fn search(root: PathBuf, kind: SearchKind, show_hidden: bool, show_tags: bool, limit: usize) -> Vec<Entry> {
    let mut out = Vec::new();
    let mut stack = vec![root.clone()];
    let needle = match &kind {
        SearchKind::Name(q) | SearchKind::Content(q) => q.to_lowercase(),
        SearchKind::Tag(t) => t.to_lowercase(),
    };
    while let Some(dir) = stack.pop() {
        let Ok(rd) = fs::read_dir(&dir) else { continue };
        for item in rd.flatten() {
            let raw_name = item.file_name();
            if !show_hidden && hidden_name(&raw_name) {
                continue;
            }
            let name = raw_name.to_string_lossy().into_owned();
            let path = item.path();
            let Ok(ft) = item.file_type() else { continue };
            if ft.is_dir() {
                stack.push(path.clone());
            }
            let hit = match &kind {
                SearchKind::Name(_) => name.to_lowercase().contains(&needle),
                SearchKind::Tag(_) => read_tags(&path).iter().any(|t| t.to_lowercase() == needle),
                SearchKind::Content(_) => !ft.is_dir() && file_contains(&path, &needle),
            };
            if hit {
                let meta = fs::metadata(&path).ok();
                let mut e = make_entry(path.clone(), meta, ft.is_symlink(), show_tags);
                e.subtitle = path
                    .parent()
                    .map(|p| p.display().to_string())
                    .unwrap_or_default()
                    .into();
                out.push(e);
                if out.len() >= limit {
                    return out;
                }
            }
        }
    }
    out
}

// ----------------------------------------------------------------------------------------------
// Properties
// ----------------------------------------------------------------------------------------------

pub fn total_size(paths: &[PathBuf]) -> (u64, u64) {
    let (mut bytes, mut files) = (0u64, 0u64);
    let mut stack: Vec<PathBuf> = paths.to_vec();
    while let Some(p) = stack.pop() {
        let Ok(m) = fs::symlink_metadata(&p) else { continue };
        if m.is_dir() {
            if let Ok(rd) = fs::read_dir(&p) {
                stack.extend(rd.flatten().map(|e| e.path()));
            }
        } else {
            bytes += m.len();
            files += 1;
        }
    }
    (bytes, files)
}

#[derive(Clone, Default)]
pub struct Props {
    pub title: String,
    pub location: String,
    pub kind: String,
    pub count: usize,
    pub modified: String,
    pub accessed: String,
    pub created: String,
    pub permissions: String,
    pub owner: String,
    pub owner_name: String,
    pub group_name: String,
    pub mode: u32,
    pub disk: u64,
    pub link_target: String,
}

pub fn props_for(paths: &[PathBuf]) -> Props {
    let mut p = Props { count: paths.len(), ..Default::default() };
    if paths.len() != 1 {
        p.title = format!("{} items", paths.len());
        p.kind = "Multiple items".into();
        p.location = paths.first().and_then(|x| x.parent()).map(|x| x.display().to_string()).unwrap_or_default();
        return p;
    }
    let path = &paths[0];
    p.title = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "/".into());
    p.location = path.parent().map(|x| x.display().to_string()).unwrap_or_default();
    if let Ok(target) = fs::read_link(path) {
        p.link_target = target.display().to_string();
    }
    if let Ok(m) = fs::metadata(path) {
        p.kind = if m.is_dir() {
            "Folder".into()
        } else {
            mime_guess::from_path(path).first().map(|m| m.essence_str().to_string()).unwrap_or_else(|| "File".into())
        };
        let fmt = |t: io::Result<SystemTime>| {
            t.map(|t| DateTime::<Local>::from(t).format("%Y-%m-%d %H:%M:%S").to_string()).unwrap_or_default()
        };
        p.modified = fmt(m.modified());
        p.accessed = fmt(m.accessed());
        p.created = fmt(m.created());
        let mode = m.permissions().mode() & 0o7777;
        p.permissions = format!("{} ({:04o})", rwx(mode), mode);
        p.owner_name = id_name("/etc/passwd", m.uid());
        p.group_name = id_name("/etc/group", m.gid());
        p.owner = format!("{} : {}", p.owner_name, p.group_name);
        p.mode = mode;
        p.disk = m.blocks().saturating_mul(512);
    }
    p
}

pub fn set_mode(path: &Path, mode: u32) -> Result<(), String> {
    fs::set_permissions(path, fs::Permissions::from_mode(mode & 0o7777)).map_err(|e| format!("Couldn't change permissions: {e}"))
}

fn rwx(mode: u32) -> String {
    let mut s = String::new();
    for shift in [6, 3, 0] {
        let b = (mode >> shift) & 7;
        s.push(if b & 4 != 0 { 'r' } else { '-' });
        s.push(if b & 2 != 0 { 'w' } else { '-' });
        s.push(if b & 1 != 0 { 'x' } else { '-' });
    }
    s
}

fn id_name(file: &str, id: u32) -> String {
    fs::read_to_string(file)
        .ok()
        .and_then(|s| {
            s.lines().find_map(|l| {
                let f: Vec<&str> = l.split(':').collect();
                (f.len() > 2 && f[2].parse::<u32>().ok() == Some(id)).then(|| f[0].to_string())
            })
        })
        .unwrap_or_else(|| id.to_string())
}


// ----------------------------------------------------------------------------------------------
// Misc
// ----------------------------------------------------------------------------------------------

/// (free, total) bytes of the filesystem holding `path`.
pub fn free_space(path: &Path) -> Option<(u64, u64)> {
    let st = rustix::fs::statvfs(path).ok()?;
    Some((st.f_bavail * st.f_frsize, st.f_blocks * st.f_frsize))
}

#[cfg_attr(not(test), allow(dead_code))]
pub fn link_here(src: &Path, dest_dir: &Path) -> io::Result<PathBuf> {
    let mut name = OsString::from("Link to ");
    name.push(src.file_name().unwrap_or_else(|| OsStr::new("link")));
    let dst = unique_dest_os(dest_dir, &name, true);
    std::os::unix::fs::symlink(src, &dst)?;
    Ok(dst)
}

pub fn duplicate_path(path: &Path) -> Result<PathBuf, String> {
    let parent = path.parent().ok_or("no parent folder")?;
    let name = path.file_name().unwrap_or_else(|| OsStr::new("copy"));
    let is_dir = fs::symlink_metadata(path).map(|m| m.is_dir()).unwrap_or(false);
    let dest = unique_dest_os(parent, name, is_dir);
    let prog = OpProgress::default();
    let t = transfer_with(&[path.to_path_buf()], parent, false, Conflict::KeepBoth, &prog);
    if let Some(e) = t.error {
        return Err(e);
    }
    t.created.into_iter().next().or(Some(dest)).ok_or_else(|| "Couldn't duplicate".into())
}

pub fn make_executable(path: &Path) -> Result<(), String> {
    let meta = fs::metadata(path).map_err(|e| e.to_string())?;
    let mut perms = meta.permissions();
    perms.set_mode(perms.mode() | 0o111);
    fs::set_permissions(path, perms).map_err(|e| e.to_string())
}

pub fn is_executable(path: &Path) -> bool {
    fs::metadata(path).map(|m| m.permissions().mode() & 0o111 != 0).unwrap_or(false)
}

pub fn is_desktop_file(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).map(|e| e.eq_ignore_ascii_case("desktop")).unwrap_or(false)
}

pub fn is_iso(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).map(|e| e.eq_ignore_ascii_case("iso")).unwrap_or(false)
}

pub fn is_script(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase()).as_deref(),
        Some("sh" | "bash" | "zsh" | "fish" | "py" | "pl" | "rb" | "js")
    )
}

pub fn can_run(path: &Path) -> bool {
    path.is_file() && (is_appimage(path) || is_desktop_file(path) || is_script(path) || is_executable(path))
}

pub fn run_path(path: &Path) -> Result<(), String> {
    if is_desktop_file(path) {
        if has_tool("gio") {
            return Command::new("gio").args(["launch", &path.to_string_lossy()]).spawn().map(|_| ()).map_err(|e| e.to_string());
        }
        if has_tool("gtk-launch") {
            let id = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            return Command::new("gtk-launch").arg(id).spawn().map(|_| ()).map_err(|e| e.to_string());
        }
    }
    if is_appimage(path) && !is_executable(path) {
        make_executable(path)?;
    }
    Command::new(path).current_dir(path.parent().unwrap_or(path)).spawn().map(|_| ()).map_err(|e| format!("Couldn't run: {e}"))
}

pub fn run_in_terminal(path: &Path, preferred: Option<&str>) -> Result<(), String> {
    let dir = path.parent().unwrap_or(path);
    let term = preferred
        .filter(|t| !t.is_empty() && (has_tool(t) || Path::new(t).is_file()))
        .map(|s| s.to_string())
        .or_else(|| crate::desktop::preferred_terminal())
        .or_else(|| first_tool(&["konsole", "gnome-terminal", "kitty", "alacritty", "wezterm", "foot", "xterm"]).map(|s| s.to_string()))
        .ok_or("No supported terminal found")?;
    let name = Path::new(&term).file_name().and_then(|n| n.to_str()).unwrap_or(&term);
    let mut cmd = Command::new(&term);
    cmd.current_dir(dir);
    match name {
        "konsole" => {
            cmd.args(["--workdir", &dir.display().to_string(), "-e"]);
            cmd.arg(path);
        }
        "gnome-terminal" | "kgx" | "gnome-console" => {
            cmd.arg(format!("--working-directory={}", dir.display()));
            cmd.args(["--", &path.display().to_string()]);
        }
        "kitty" => {
            cmd.args(["--directory", &dir.display().to_string()]);
            cmd.arg(path);
        }
        _ => {
            cmd.arg("-e");
            cmd.arg(path);
        }
    }
    cmd.spawn().map(|_| ()).map_err(|e| format!("Couldn't start {term}: {e}"))
}

pub fn mount_iso(path: &Path) -> Result<PathBuf, String> {
    if has_tool("udisksctl") {
        let out = Command::new("udisksctl")
            .args(["loop-setup", "-f", &path.to_string_lossy(), "--no-user-interaction"])
            .output()
            .map_err(|e| e.to_string())?;
        let text = String::from_utf8_lossy(&out.stdout);
        if let Some(dev) = text.split_whitespace().find(|w| w.starts_with("/dev/loop")) {
            let dev = dev.trim_end_matches('.');
            return mount_device(dev);
        }
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            if !err.trim().is_empty() {
                return Err(err.lines().next().unwrap_or("Couldn't mount ISO").to_string());
            }
        }
    }
    if has_tool("gio") {
        let uri = file_uri(path);
        run(Command::new("gio").args(["mount", &uri]))?;
        return Ok(path.to_path_buf());
    }
    Err("Install udisks2 to mount ISO images".into())
}

pub fn extract_to(archive: &Path, dest_parent: &Path) -> Result<PathBuf, String> {
    let stem = archive_extract_name(archive);
    let out = unique_dest_os(dest_parent, &stem, true);
    fs::create_dir(&out).map_err(|e| e.to_string())?;
    if let Err(e) = extract_into(archive, &out) {
        return Err(cleanup_dir(&out, e));
    }
    Ok(out)
}

pub fn folder_item_count(dir: &Path) -> u64 {
    fs::read_dir(dir).map(|rd| rd.flatten().count() as u64).unwrap_or(0)
}

pub fn list_subfolders(dir: &Path) -> Vec<(String, PathBuf)> {
    let mut out = Vec::new();
    let Ok(rd) = fs::read_dir(dir) else { return out };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            if hidden_name(&e.file_name()) {
                continue;
            }
            let name = e.file_name().to_string_lossy().into_owned();
            out.push((name, p));
        }
    }
    out.sort_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()));
    out
}

fn desktop_id(id: &str) -> String {
    if id.ends_with(".desktop") {
        id.to_string()
    } else {
        format!("{id}.desktop")
    }
}

/// Rewrites one `[Default Applications]` line and keeps the app in `[Added Associations]`.
pub fn upsert_default_application(raw: &str, mime: &str, desktop: &str) -> String {
    let key = format!("{mime}=");
    let mut out = String::new();
    let mut section = String::new();
    let mut saw_default = false;
    let mut wrote_default = false;
    let mut saw_added = false;
    let mut wrote_added = false;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            if section == "[Default Applications]" && !wrote_default {
                out.push_str(&format!("{mime}={desktop}\n"));
                wrote_default = true;
            }
            if section == "[Added Associations]" && !wrote_added {
                out.push_str(&format!("{mime}={desktop};\n"));
                wrote_added = true;
            }
            section = trimmed.to_string();
            if section == "[Default Applications]" {
                saw_default = true;
            }
            if section == "[Added Associations]" {
                saw_added = true;
            }
            out.push_str(line);
            out.push('\n');
            continue;
        }
        if section == "[Default Applications]" && trimmed.starts_with(&key) {
            if !wrote_default {
                out.push_str(&format!("{mime}={desktop}\n"));
                wrote_default = true;
            }
            continue;
        }
        if section == "[Added Associations]" && trimmed.starts_with(&key) {
            if !wrote_added {
                let mut ids: Vec<&str> = trimmed[key.len()..].split(';').map(str::trim).filter(|s| !s.is_empty()).collect();
                if !ids.iter().any(|id| *id == desktop) {
                    ids.insert(0, desktop);
                }
                out.push_str(&format!("{mime}={};\n", ids.join(";")));
                wrote_added = true;
            }
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    if section == "[Default Applications]" && !wrote_default {
        out.push_str(&format!("{mime}={desktop}\n"));
        wrote_default = true;
    }
    if section == "[Added Associations]" && !wrote_added {
        out.push_str(&format!("{mime}={desktop};\n"));
        wrote_added = true;
    }
    if !saw_default {
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str("[Default Applications]\n");
        out.push_str(&format!("{mime}={desktop}\n"));
    } else if !wrote_default {
        out.push_str(&format!("{mime}={desktop}\n"));
    }
    if !saw_added {
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str("[Added Associations]\n");
        out.push_str(&format!("{mime}={desktop};\n"));
    } else if !wrote_added {
        out.push_str(&format!("{mime}={desktop};\n"));
    }
    out
}

pub fn set_default_app(path: &Path, desktop_id_in: &str) -> Result<(), String> {
    let desktop = desktop_id(desktop_id_in);
    let mimes = mime_family(path);
    if mimes.is_empty() {
        return Err("Couldn't tell what type this file is".into());
    }
    let config_home = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|| home_dir().join(".config"));
    fs::create_dir_all(&config_home).map_err(|e| e.to_string())?;
    let list = config_home.join("mimeapps.list");
    let mut raw = fs::read_to_string(&list).unwrap_or_else(|_| "[Default Applications]\n".into());
    for mime in &mimes {
        raw = upsert_default_application(&raw, mime, &desktop);
    }
    fs::write(&list, raw).map_err(|e| format!("Couldn't save the default app: {e}"))?;
    if has_tool("xdg-mime") {
        for mime in &mimes {
            let _ = Command::new("xdg-mime").args(["default", &desktop, mime]).output();
        }
    }
    Ok(())
}

pub fn mime_of(path: &Path) -> String {
    mime_for(path)
}

pub fn open_terminal_with(dir: &Path, preferred: Option<&str>) -> bool {
    if let Some(pref) = preferred.filter(|t| !t.is_empty()) {
        if has_tool(pref) || Path::new(pref).is_file() {
            let args = crate::desktop::terminal_args(pref, dir);
            if Command::new(pref).args(args).current_dir(dir).spawn().is_ok() {
                return true;
            }
        }
    }
    open_terminal(dir)
}

pub fn editor_bin(preferred: Option<&str>) -> Option<String> {
    if let Some(pref) = preferred.filter(|t| !t.is_empty()) {
        if has_tool(pref) || Path::new(pref).is_file() {
            return Some(pref.to_string());
        }
    }
    first_tool(&["kate", "kwrite", "code", "codium", "gedit", "xed", "mousepad"]).map(|s| s.to_string())
}

pub fn bluetooth_send_tool() -> Option<&'static str> {
    first_tool(&["blueman-sendto", "gnome-bluetooth-sendto", "bluetooth-sendto"])
}

/// Desktop "single click to open": KDE first, then GNOME Files, otherwise double click.
pub fn kde_single_click() -> bool {
    match fs::read_to_string(home_dir().join(".config/kdeglobals")) {
        Err(_) => crate::desktop::gnome_single_click().unwrap_or(false),
        Ok(raw) => {
            let mut in_kde = false;
            for line in raw.lines() {
                let line = line.trim();
                if line.starts_with('[') {
                    in_kde = line == "[KDE]";
                } else if in_kde {
                    if let Some(v) = line.strip_prefix("SingleClick=") {
                        return v.trim() != "false";
                    }
                }
            }
            true
        }
    }
}

pub fn debug_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("KFILES_DEBUG").is_some())
}

#[macro_export]
macro_rules! dbg_log {
    ($($arg:tt)*) => {
        if $crate::fsops::debug_enabled() {
            eprintln!("[kfiles] {}", format!($($arg)*));
        }
    };
}


#[cfg(test)]
mod tests {
    use super::*;

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    fn tmpdir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("kfiles-test-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn duplicate_link_and_folder_count() {
        let d = tmpdir("dup");
        let f = d.join("note.txt");
        fs::write(&f, "hi").unwrap();
        let copy = duplicate_path(&f).unwrap();
        assert!(copy.exists() && copy != f);
        let link = link_here(&f, &d).unwrap();
        assert!(link.symlink_metadata().unwrap().file_type().is_symlink());
        assert_eq!(folder_item_count(&d), 3);
        make_executable(&f).unwrap();
        assert!(is_executable(&f));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn git_quoted_paths_and_folder_status() {
        assert_eq!(unquote_git_path("plain.txt"), "plain.txt");
        assert_eq!(unquote_git_path("\"file name.txt\""), "file name.txt");
        assert_eq!(unquote_git_path("\"caf\\303\\251.txt\""), "café.txt");
        let d = tmpdir("git-status");
        let src = d.join("src");
        fs::create_dir_all(&src).unwrap();
        let file = src.join("main.rs");
        fs::write(&file, "fn main() {}").unwrap();
        let mut files = HashMap::new();
        files.insert(file.clone(), "M".into());
        let info = GitInfo { branch: "main".into(), dirty: 1, files };
        assert_eq!(info.status_for(&file).as_deref(), Some("M"));
        assert_eq!(info.status_for(&src).as_deref(), Some("•"));
        assert_eq!(info.status_for(&d.join("README.md")), None);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn natural_sort_orders_numbers() {
        let mut v = vec!["file10", "file2", "file1", "File3"];
        v.sort_by(|a, b| natural_cmp(&a.to_lowercase(), &b.to_lowercase()));
        assert_eq!(v, ["file1", "file2", "File3", "file10"]);
    }

    #[test]
    fn exec_field_codes() {
        let p = vec![PathBuf::from("/a b/x.txt"), PathBuf::from("/c.txt")];
        let (bin, args) = exec_args("kate --new %F", &p).unwrap();
        assert_eq!(bin, "kate");
        assert_eq!(args, ["--new", "/a b/x.txt", "/c.txt"]);
        let (_, args) = exec_args("\"/usr/bin/my app\" --file=%f %i", &p).unwrap();
        assert_eq!(args, ["--file=/a b/x.txt"]);
        let (_, args) = exec_args("viewer", &p).unwrap();
        assert_eq!(args.len(), 2); // no field code: files appended
    }

    #[test]
    fn unique_dest_keeps_non_utf8_names() {
        use std::os::unix::ffi::OsStringExt;
        let d = tmpdir("odd-name");
        let name = OsString::from_vec(vec![b'n', 0xff, b't']);
        fs::write(d.join(&name), "one").unwrap();
        let next = unique_dest_os(&d, &name, false);
        assert_eq!(next.file_name().unwrap().as_encoded_bytes(), &[b'n', 0xff, b't', b' ', b'(', b'2', b')']);
        let hidden = OsString::from_vec(vec![b'.', 0xfe]);
        assert!(hidden_name(&hidden));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn unique_names_and_transfer_undo() {
        let d = tmpdir("xfer");
        let src = d.join("a.txt");
        fs::write(&src, "hello").unwrap();
        fs::create_dir(d.join("sub")).unwrap();
        fs::write(d.join("sub/inner.txt"), "x").unwrap();
        // copy into same folder: auto-renamed
        let t = transfer(&[src.clone()], &d, false);
        assert!(t.error.is_none());
        assert_eq!(t.pairs[0].1, d.join("a (2).txt"));
        // copy a folder tree, then move it
        let t = transfer(&[d.join("sub")], &d, false);
        assert_eq!(t.pairs[0].1, d.join("sub (2)"));
        assert!(d.join("sub (2)/inner.txt").exists());
        let dest = d.join("dest");
        fs::create_dir(&dest).unwrap();
        let t = transfer(&[d.join("sub (2)")], &dest, true);
        assert!(dest.join("sub (2)/inner.txt").exists() && !d.join("sub (2)").exists());
        // undo the move
        perform_undo(Undo::Moved(t.pairs)).unwrap();
        assert!(d.join("sub (2)/inner.txt").exists());
        // folder into itself is refused
        let t = transfer(&[d.join("sub")], &d.join("sub"), false);
        assert!(t.error.is_some());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn thumbnails_are_generated_into_the_shared_cache() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let d = tmpdir("thumb");
        let cache = d.join("cache");
        // Safe here: only this test touches XDG_CACHE_HOME.
        unsafe { std::env::set_var("XDG_CACHE_HOME", &cache) };
        let mut img = image::RgbImage::new(900, 600);
        for (x, y, p) in img.enumerate_pixels_mut() {
            *p = image::Rgb([(x % 255) as u8, (y % 255) as u8, 120]);
        }
        let png_path = d.join("photo one.png");
        let jpg_path = d.join("photo.jpg");
        img.save(&png_path).unwrap();
        img.save(&jpg_path).unwrap();
        for src in [&png_path, &jpg_path] {
            assert!(cached_thumbnail(src, None).is_none());
            let out = make_thumbnail(src).expect("thumbnail should be produced");
            assert!(out.starts_with(&cache));
            let (w, h) = image::image_dimensions(&out).unwrap();
            assert_eq!((w, h), (256, 171));
            // The freedesktop spec metadata must be present so Dolphin accepts the file.
            let dec = png::Decoder::new(io::BufReader::new(fs::File::open(&out).unwrap()));
            let reader = dec.read_info().unwrap();
            let texts: Vec<String> =
                reader.info().uncompressed_latin1_text.iter().map(|t| t.keyword.clone()).collect();
            assert!(texts.contains(&"Thumb::URI".to_string()), "{texts:?}");
            assert!(texts.contains(&"Thumb::MTime".to_string()));
            assert!(cached_thumbnail(src, None).is_some());
        }
        // URI is percent-encoded per spec
        assert!(file_uri(&png_path).contains("photo%20one.png"));
        let batch = thumbnail_batch(vec![png_path.clone(), d.join("missing.png")]);
        assert!(batch.iter().any(|(p, t)| *p == png_path && t.is_some()));
        assert!(batch.iter().any(|(_, t)| t.is_none()));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn stale_thumbnails_are_ignored_after_the_source_changes() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let d = tmpdir("thumb-stale");
        let cache = d.join("cache");
        unsafe { std::env::set_var("XDG_CACHE_HOME", &cache) };
        let src = d.join("clip-source.png");
        image::RgbImage::from_pixel(32, 24, image::Rgb([20, 40, 60])).save(&src).unwrap();
        make_thumbnail(&src).expect("thumbnail");
        let modified = fs::metadata(&src).unwrap().modified().ok();
        assert!(cached_thumbnail(&src, modified).is_some());
        std::thread::sleep(std::time::Duration::from_millis(20));
        image::RgbImage::from_pixel(32, 24, image::Rgb([200, 10, 10])).save(&src).unwrap();
        let newer = fs::metadata(&src).unwrap().modified().ok();
        assert!(cached_thumbnail(&src, newer).is_none(), "rewritten files must not keep the old thumbnail");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn short_videos_still_get_a_thumbnail() {
        if which("ffmpeg").is_none() {
            return;
        }
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let d = tmpdir("thumb-short-video");
        let cache = d.join("cache");
        unsafe { std::env::set_var("XDG_CACHE_HOME", &cache) };
        let src = d.join("trim.mp4");
        let ok = Command::new("ffmpeg")
            .args(["-y", "-v", "error", "-f", "lavfi", "-i", "color=c=red:s=80x60:d=1", "-pix_fmt", "yuv420p"])
            .arg(&src)
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if !ok {
            let _ = fs::remove_dir_all(&d);
            return;
        }
        let out = make_thumbnail(&src).expect("a clip shorter than 3s should still thumbnail");
        assert!(out.is_file());
        assert!(video_thumb_has_film_strip(&out), "video thumbnails should keep the film-strip edges");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn plain_video_thumbnails_are_replaced_with_film_strips() {
        if which("ffmpeg").is_none() {
            return;
        }
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let d = tmpdir("thumb-film-strip");
        let cache = d.join("cache");
        unsafe { std::env::set_var("XDG_CACHE_HOME", &cache) };
        let src = d.join("clip.mp4");
        let ok = Command::new("ffmpeg")
            .args(["-y", "-v", "error", "-f", "lavfi", "-i", "color=c=green:s=80x60:d=1", "-pix_fmt", "yuv420p"])
            .arg(&src)
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if !ok {
            let _ = fs::remove_dir_all(&d);
            return;
        }
        let plain = thumb_cache_path(&src, "large");
        fs::create_dir_all(plain.parent().unwrap()).unwrap();
        image::RgbaImage::from_pixel(256, 144, image::Rgba([20, 80, 20, 255])).save(&plain).unwrap();
        assert!(cached_thumbnail(&src, fs::metadata(&src).ok().and_then(|m| m.modified().ok())).is_none());
        let out = make_thumbnail(&src).expect("plain cached frames should be rebuilt");
        assert!(video_thumb_has_film_strip(&out));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn open_with_reads_desktop_entries_and_mime_cache() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let d = tmpdir("apps");
        let apps = d.join("share/applications");
        fs::create_dir_all(&apps).unwrap();
        fs::write(
            apps.join("viewer.desktop"),
            "[Desktop Entry]\nType=Application\nName=Fancy Viewer\nExec=fancy %f\nIcon=fancy\n",
        )
        .unwrap();
        fs::write(
            apps.join("hidden.desktop"),
            "[Desktop Entry]\nType=Application\nName=Hidden\nExec=h %f\nNoDisplay=true\n",
        )
        .unwrap();
        fs::write(apps.join("mimeinfo.cache"), "[MIME Cache]\nimage/png=hidden.desktop;viewer.desktop;\n").unwrap();
        unsafe {
            std::env::set_var("XDG_DATA_HOME", d.join("nothing"));
            std::env::set_var("XDG_DATA_DIRS", d.join("share"));
        }
        let found = apps_for(Path::new("/tmp/some picture.png"));
        assert_eq!(found.len(), 1, "hidden entries must be skipped");
        assert_eq!(found[0].name, "Fancy Viewer");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn default_app_is_written_for_the_desktop_mime_and_its_alias() {
        let raw = "[Default Applications]\nvideo/x-matroska=mpv.desktop\n\n[Added Associations]\nvideo/x-matroska=mpv.desktop;\n";
        let next = upsert_default_application(raw, "video/matroska", "vlc.desktop");
        assert!(next.contains("video/matroska=vlc.desktop"));
        assert!(next.contains("video/x-matroska=mpv.desktop"));
        let replaced = upsert_default_application(&next, "video/x-matroska", "vlc.desktop");
        assert!(replaced.contains("video/x-matroska=vlc.desktop"));
        assert!(!replaced.contains("video/x-matroska=mpv.desktop"));

        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let d = tmpdir("default-app");
        let cfg = d.join("config");
        fs::create_dir_all(&cfg).unwrap();
        let file = d.join("clip.mkv");
        fs::write(&file, b"mkv").unwrap();
        unsafe {
            std::env::set_var("XDG_CONFIG_HOME", &cfg);
        }
        set_default_app(&file, "vlc").unwrap();
        let saved = fs::read_to_string(cfg.join("mimeapps.list")).unwrap();
        assert!(saved.contains("vlc.desktop"), "{saved}");
        assert!(
            saved.contains("video/matroska=vlc.desktop") || saved.contains("video/x-matroska=vlc.desktop"),
            "{saved}"
        );
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn tags_roundtrip_when_xattrs_are_supported() {
        let d = tmpdir("tags");
        let f = d.join("t.txt");
        fs::write(&f, "x").unwrap();
        if xattr::set(&f, "user.test", b"1").is_err() {
            eprintln!("xattrs unsupported here; skipping");
            return;
        }
        toggle_tag(&f, "Red").unwrap();
        toggle_tag(&f, "Blue").unwrap();
        assert_eq!(read_tags(&f).iter().map(|t| t.to_string()).collect::<Vec<_>>(), ["Red", "Blue"]);
        toggle_tag(&f, "red").unwrap();
        assert_eq!(read_tags(&f).len(), 1);
        toggle_tag(&f, "Blue").unwrap();
        assert!(read_tags(&f).is_empty());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn transfer_policies_progress_and_cancel() {
        let d = tmpdir("policy");
        let dest = d.join("dest");
        fs::create_dir(&dest).unwrap();
        fs::write(d.join("a.txt"), vec![1u8; 700_000]).unwrap();
        fs::write(dest.join("a.txt"), "old").unwrap();
        fs::create_dir_all(d.join("tree/sub")).unwrap();
        fs::write(d.join("tree/new.txt"), "n").unwrap();
        fs::write(d.join("tree/sub/x.txt"), "x").unwrap();
        fs::create_dir_all(dest.join("tree")).unwrap();
        fs::write(dest.join("tree/keep.txt"), "k").unwrap();
        let items = vec![d.join("a.txt"), d.join("tree")];
        assert_eq!(find_conflicts(&items, &dest, false), ["a.txt", "tree"]);

        // Skip leaves the destination alone but still counts the bytes as handled.
        let p = OpProgress::default();
        let t = transfer_with(&items, &dest, false, Conflict::Skip, &p);
        assert!(t.error.is_none() && t.pairs.is_empty());
        assert_eq!(fs::read_to_string(dest.join("a.txt")).unwrap(), "old");
        assert_eq!(p.fraction(), 1.0);

        // Keep both renames.
        let t = transfer_with(&items[..1], &dest, false, Conflict::KeepBoth, &OpProgress::default());
        assert_eq!(t.pairs[0].1, dest.join("a (2).txt"));

        // Replace overwrites files and merges folders, and reports full progress.
        let p = OpProgress::default();
        let t = transfer_with(&items, &dest, false, Conflict::Replace, &p);
        assert!(t.error.is_none(), "{:?}", t.error);
        assert_eq!(fs::metadata(dest.join("a.txt")).unwrap().len(), 700_000);
        assert!(dest.join("tree/keep.txt").exists(), "merge must keep existing files");
        assert!(dest.join("tree/sub/x.txt").exists() && dest.join("tree/new.txt").exists());
        assert_eq!(p.total.load(AtomicOrdering::Relaxed), 700_002);
        assert_eq!(p.done.load(AtomicOrdering::Relaxed), 700_002);
        assert_eq!(p.bytes(), (700_002, 700_002));
        assert!(p.status_line().starts_with("100%"));

        // Moving with replace removes the sources.
        fs::write(d.join("m.txt"), "m").unwrap();
        fs::write(dest.join("m.txt"), "old").unwrap();
        let t = transfer_with(&[d.join("m.txt")], &dest, true, Conflict::Replace, &OpProgress::default());
        assert_eq!(fs::read_to_string(dest.join("m.txt")).unwrap(), "m");
        assert!(!d.join("m.txt").exists() && t.pairs.len() == 1);

        // Cancelling stops before touching anything, and a cancelled file copy leaves no partial file.
        let p = OpProgress::default();
        p.cancel.store(true, AtomicOrdering::Relaxed);
        let t = transfer_with(&items, &d.join("never"), false, Conflict::KeepBoth, &p);
        assert!(t.cancelled && t.pairs.is_empty());
        assert!(copy_file_chunked(&d.join("a.txt"), &d.join("partial.bin"), &p).is_err());
        assert!(!d.join("partial.bin").exists());
        fs::write(d.join("keep.txt"), "old").unwrap();
        assert!(copy_file_chunked(&d.join("a.txt"), &d.join("keep.txt"), &p).is_err());
        assert_eq!(fs::read_to_string(d.join("keep.txt")).unwrap(), "old");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn rename_patterns_and_groups() {
        let d = tmpdir("rename");
        let a = d.join("photo.jpg");
        fs::write(&a, "x").unwrap();
        assert_eq!(expand_rename("Pic {n:02}.{ext}", &a, 3), "Pic 03.jpg");
        assert_eq!(expand_rename("{stem}-{date}", &a, 1).starts_with("photo-"), true);
        let e = make_entry(a.clone(), fs::metadata(&a).ok(), false, false);
        assert_eq!(group_label(&e, crate::model::GroupBy::Name), "P");
        let renamed = bulk_rename(&[a.clone()], "shot.jpg").unwrap();
        assert_eq!(renamed[0].1.file_name().unwrap(), "shot.jpg");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn bulk_rename_can_shift_onto_a_selected_name() {
        let d = tmpdir("rename-shift");
        let second = d.join("2.txt");
        let third = d.join("3.txt");
        fs::write(&second, "two").unwrap();
        fs::write(&third, "three").unwrap();
        // `{n}` turns these into 1.txt and 2.txt. 2.txt is still occupied by a selected file.
        let pairs = bulk_rename(&[second.clone(), third.clone()], "{n}.txt").unwrap();
        assert_eq!(pairs.len(), 2);
        assert_eq!(fs::read_to_string(d.join("1.txt")).unwrap(), "two");
        assert_eq!(fs::read_to_string(d.join("2.txt")).unwrap(), "three");
        assert!(!third.exists());

        let dangling = d.join("gone.txt");
        std::os::unix::fs::symlink(d.join("missing-target"), &dangling).unwrap();
        assert!(!dangling.exists());
        assert!(path_present(&dangling));
        let src = d.join("src.txt");
        fs::write(&src, "s").unwrap();
        let err = bulk_rename(&[src], "gone.txt").unwrap_err();
        assert!(err.contains("already exists"), "{err}");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn bulk_rename_does_not_overwrite_a_selected_file_that_keeps_its_name() {
        let d = tmpdir("rename-clash");
        let md = d.join("notes.md");
        let txt = d.join("notes.txt");
        fs::write(&md, "markdown").unwrap();
        fs::write(&txt, "plain").unwrap();
        let err = bulk_rename(&[md.clone(), txt.clone()], "{stem}.txt").unwrap_err();
        assert!(err.contains("already exists"), "{err}");
        assert_eq!(fs::read_to_string(&md).unwrap(), "markdown");
        assert_eq!(fs::read_to_string(&txt).unwrap(), "plain");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn replace_can_be_undone_and_undo_refuses_to_clobber() {
        let d = tmpdir("replace-undo");
        let src_dir = d.join("src");
        let dest = d.join("dest");
        fs::create_dir(&src_dir).unwrap();
        fs::create_dir(&dest).unwrap();
        fs::write(src_dir.join("note.txt"), "new").unwrap();
        fs::write(dest.join("note.txt"), "old").unwrap();
        let t = transfer_with(&[src_dir.join("note.txt")], &dest, false, Conflict::Replace, &OpProgress::default());
        assert!(t.error.is_none(), "{:?}", t.error);
        assert_eq!(fs::read_to_string(dest.join("note.txt")).unwrap(), "new");
        assert!(!t.displaced.is_empty());
        perform_undo(Undo::CopiedOver { created: t.created.clone(), displaced: t.displaced.clone() }).unwrap();
        assert_eq!(fs::read_to_string(dest.join("note.txt")).unwrap(), "old");

        fs::write(d.join("from.txt"), "x").unwrap();
        fs::rename(d.join("from.txt"), d.join("to.txt")).unwrap();
        fs::write(d.join("from.txt"), "blocker").unwrap();
        let err = perform_undo(Undo::Rename { from: d.join("from.txt"), to: d.join("to.txt") }).unwrap_err();
        assert!(err.contains("already exists"), "{err}");
        assert_eq!(fs::read_to_string(d.join("from.txt")).unwrap(), "blocker");
        assert_eq!(fs::read_to_string(d.join("to.txt")).unwrap(), "x");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn content_search_finds_text_inside_files() {
        let d = tmpdir("content");
        fs::write(d.join("note.txt"), "hello unique-needle world").unwrap();
        fs::write(d.join("other.txt"), "nothing here").unwrap();
        let hits = search(d.clone(), SearchKind::Content("unique-needle".into()), false, false, 20);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].name.to_string(), "note.txt");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn file_uris_roundtrip_and_startup_paths_skip_flags() {
        let d = tmpdir("uri");
        let f = d.join("a b.txt");
        fs::write(&f, "x").unwrap();
        let uri = file_uri(&f);
        assert!(uri.contains("%20"));
        assert_eq!(file_uri_to_path(&uri).as_deref(), Some(f.as_path()));
        use std::os::unix::ffi::OsStringExt;
        let odd = d.join(std::ffi::OsString::from_vec(b"odd-\xFF.txt".to_vec()));
        let odd_uri = file_uri(&odd);
        assert!(odd_uri.contains("%FF"), "{odd_uri}");
        assert!(!odd_uri.contains('\u{FFFD}'), "{odd_uri}");
        let got = startup_paths([
            std::ffi::OsString::from("--flag"),
            f.clone().into_os_string(),
            std::ffi::OsString::from(uri.clone()),
            std::ffi::OsString::from("missing-kfiles-path"),
        ]);
        assert_eq!(got, vec![f.clone(), f]);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn recent_files_merge_xbel_kde_and_own_history() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let d = tmpdir("recent");
        let data = d.join("data");
        let cfg = d.join("cfg");
        fs::create_dir_all(data.join("RecentDocuments")).unwrap();
        let a = d.join("with space.txt");
        let b = d.join("kde.txt");
        let c = d.join("own.txt");
        for f in [&a, &b, &c] {
            fs::write(f, "x").unwrap();
        }
        fs::write(
            data.join("recently-used.xbel"),
            format!(
                "<xbel><bookmark href=\"file://{}/with%20space.txt\" added=\"2020-01-01T00:00:00Z\" modified=\"2020-01-02T00:00:00Z\"></bookmark>\
                 <bookmark href=\"file:///definitely/missing.txt\" modified=\"2021-01-01T00:00:00Z\"></bookmark></xbel>",
                d.display()
            ),
        )
        .unwrap();
        fs::write(data.join("RecentDocuments/k.desktop"), format!("[Desktop Entry]\nURL=file://{}\n", b.display())).unwrap();
        unsafe {
            std::env::set_var("XDG_DATA_HOME", &data);
            std::env::set_var("XDG_CONFIG_HOME", &cfg);
        }
        record_recent(&c);
        let names: Vec<String> = recent_files(10).iter().map(|e| e.name.to_string()).collect();
        assert!(names.contains(&"with space.txt".to_string()), "{names:?}");
        assert!(names.contains(&"kde.txt".to_string()) && names.contains(&"own.txt".to_string()));
        assert!(!names.iter().any(|n| n == "missing.txt"));
        assert_eq!(names[0], "own.txt", "own history was just recorded, so it is newest");
        assert!(is_home_page(&home_page()) && parent_of(&home_page()).is_none());
        assert_eq!(action_dir(&home_page()), home_dir());
        assert_eq!(action_dir(Path::new("/tmp")), PathBuf::from("/tmp"));
        assert!(!personal_folder_label().is_empty());
        assert_eq!(file_icon_key(Path::new("Photo.PNG")), "png");
        assert_eq!(file_icon_key(Path::new("src.tar.gz")), ".tar.gz");
        assert_eq!(file_icon_key(Path::new("notes.gz")), "gz");
        assert_eq!(file_icon_key(Path::new("Makefile")), "name:makefile");
        let _ = fs::remove_dir_all(&d);
    }

    const LSBLK_SAMPLE: &str = r#"NAME="sda" PATH="/dev/sda" LABEL="" FSTYPE="" SIZE="500107862016" MOUNTPOINT="" RM="0" HOTPLUG="0" TYPE="disk" MODEL="Samsung SSD 970" PKNAME=""
NAME="sda1" PATH="/dev/sda1" LABEL="" FSTYPE="vfat" SIZE="536870912" MOUNTPOINT="/boot" RM="0" HOTPLUG="0" TYPE="part" MODEL="" PKNAME="sda"
NAME="sda2" PATH="/dev/sda2" LABEL="arch" FSTYPE="ext4" SIZE="499000000000" MOUNTPOINT="/" RM="0" HOTPLUG="0" TYPE="part" MODEL="" PKNAME="sda"
NAME="sdb" PATH="/dev/sdb" LABEL="" FSTYPE="" SIZE="15518924800" MOUNTPOINT="" RM="1" HOTPLUG="1" TYPE="disk" MODEL="USB DISK 3.0" PKNAME=""
NAME="sdb1" PATH="/dev/sdb1" LABEL="MY\x20USB" FSTYPE="exfat" SIZE="15518924800" MOUNTPOINT="" RM="1" HOTPLUG="1" TYPE="part" MODEL="" PKNAME="sdb"
NAME="sdc1" PATH="/dev/sdc1" LABEL="SD CARD" FSTYPE="vfat" SIZE="31914983424" MOUNTPOINT="/run/media/six/SD\x20CARD" RM="1" HOTPLUG="1" TYPE="part" MODEL="" PKNAME="sdc"
NAME="sdd1" PATH="/dev/sdd1" LABEL="" FSTYPE="LVM2_member" SIZE="1000000000" MOUNTPOINT="" RM="1" HOTPLUG="1" TYPE="part" MODEL="" PKNAME="sdd"
NAME="nvme0n1p3" PATH="/dev/nvme0n1p3" LABEL="Windows" FSTYPE="ntfs" SIZE="200000000000" MOUNTPOINT="" RM="0" HOTPLUG="0" TYPE="part" MODEL="" PKNAME="nvme0n1"
"#;

    #[test]
    fn usb_sticks_and_cards_are_listed_even_when_not_mounted() {
        let blocks = parse_lsblk(LSBLK_SAMPLE);
        assert_eq!(blocks.len(), 8);
        assert_eq!(blocks[4].label, "MY USB", "\\x20 must be decoded");
        assert!(blocks[3].rm && blocks[3].hotplug && blocks[3].model == "USB DISK 3.0");
        let mounts = "/dev/sda2 / ext4 rw 0 0\n/dev/sda2 /home ext4 rw 0 0\n/dev/sda1 /boot vfat rw 0 0\n\
                      /dev/sdc1 /run/media/six/SD\\040CARD vfat rw 0 0\ntmpfs /tmp tmpfs rw 0 0\n";
        let drives = build_drives(mounts, &blocks, &HashMap::new(), &|_| Some((1_000, 5_000)));
        let names: Vec<String> = drives.iter().map(|d| d.name.to_string()).collect();
        assert_eq!(names, ["arch", "SD CARD", "MY USB"], "root once, mounted card, unmounted stick: {names:?}");
        let card = &drives[1];
        assert!(card.mounted && card.removable && card.path == Path::new("/run/media/six/SD CARD"));
        assert_eq!(card.parent.as_deref(), Some("/dev/sdc"));
        let usb = &drives[2];
        assert!(!usb.mounted && usb.path.as_os_str().is_empty());
        assert_eq!(usb.device.as_deref(), Some("/dev/sdb1"));
        assert_eq!(usb.parent.as_deref(), Some("/dev/sdb"), "power-off targets the whole disk");
        assert_eq!(usb.total, 15_518_924_800);
        // LVM members and internal unmounted partitions are not offered.
        assert!(!names.iter().any(|n| n.contains("Windows") || n.contains("1 GB")));
    }

    #[test]
    fn mounted_path_is_parsed_from_udisksctl_output() {
        assert_eq!(
            parse_mounted_path("Mounted /dev/sdb1 at /run/media/six/MY USB.\n"),
            Some(PathBuf::from("/run/media/six/MY USB"))
        );
        assert_eq!(parse_mounted_path("nothing"), None);
    }

    #[test]
    fn long_and_odd_names_are_shortened_safely() {
        assert_eq!(clean_name("bad\nname\t.txt"), "bad name .txt");
        let e = elide_middle("juju 💰 - game of the year with a very long tail.mp4", 24);
        assert!(text_units(&e) <= 24, "{e} = {}", text_units(&e));
        assert!(e.ends_with(".mp4") && e.contains('…'), "{e}");
        let e = elide_middle("a_very_very_long_file_name_without_any_spaces_that_keeps_going.tar.gz", 22);
        assert!(text_units(&e) <= 22 && e.ends_with(".gz"), "{e}");
        let e = elide_middle("日本語のファイル名がとても長い場合のテスト用ファイル名です.txt", 20);
        assert!(text_units(&e) <= 20 && e.ends_with(".txt"), "{e}");
        assert_eq!(elide_middle("short.txt", 24), "short.txt");
        let alpha = elide_path("/tmp/uh/demo/alpha", 14);
        let beta = elide_path("/tmp/uh/demo/beta", 14);
        assert_ne!(alpha, beta, "{alpha} vs {beta}");
        assert!(alpha.ends_with("alpha") && beta.ends_with("beta"), "{alpha} {beta}");
        assert!(alpha.contains('…') && beta.contains('…'), "{alpha} {beta}");
        assert_eq!(elide_path("/tmp/uh/demo/alpha", 40), "/tmp/uh/demo/alpha");
        let (a, b) = split_two_lines("juju 💰 - game of the year.mp4", 13);
        assert!(text_units(&a) <= 13 && text_units(&b) <= 13, "{a:?} / {b:?}");
        assert!(b.ends_with(".mp4"), "extension must survive: {b:?}");
        let (a, b) = split_two_lines("tiny.txt", 13);
        assert_eq!((a.as_str(), b.as_str()), ("tiny.txt", ""));
        let (a, b) = split_two_lines(&"w".repeat(60), 13);
        assert!(text_units(&a) <= 13 && text_units(&b) <= 13 && b.contains('…'));
        let e = elide_middle(&"x".repeat(100), 20);
        assert!(text_units(&e) <= 20 && e.contains('…'));
    }

    #[test]
    fn svg_icons_are_rewritten_onto_a_large_canvas() {
        let src = r#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16"><rect width="16" height="16"/></svg>"#;
        let out = rewrite_svg_canvas(src, 192).unwrap();
        assert!(out.contains("width=\"192\""), "{out}");
        assert!(out.contains("height=\"192\""), "{out}");
        assert!(out.contains("viewBox=\"0 0 16 16\""), "{out}");
        let tag = &out[out.find("<svg").unwrap()..=out.find('>').unwrap()];
        assert!(!tag.contains("width=\"16\""), "{tag}");
        let inkscape = "<svg\n   width=\"16\"\n   height=\"16\"\n   viewBox=\"0 0 16 16\"\n   xmlns=\"http://www.w3.org/2000/svg\">\n</svg>";
        let out = rewrite_svg_canvas(inkscape, 192).unwrap();
        assert!(out.contains("width=\"192\"") && out.contains("viewBox=\"0 0 16 16\""), "{out}");
        let tag = &out[out.find("<svg").unwrap()..=out.find('>').unwrap()];
        assert!(!tag.to_ascii_lowercase().contains("width=\"16\""), "{tag}");
        let stroked = r#"<svg stroke-width="2" viewBox="0 0 24 24"></svg>"#;
        let out = rewrite_svg_canvas(stroked, 192).unwrap();
        assert!(out.contains("stroke-width=\"2\""), "{out}");
        let computer = "<svg\n   width=\"64\"\n   height=\"64\"\n   id=\"svg132\">\n<rect width=\"64\" height=\"64\"/></svg>";
        let out = rewrite_svg_canvas(computer, 192).unwrap();
        assert!(out.contains("viewBox=\"0 0 64 64\""), "{out}");
        assert!(out.contains("width=\"192\""), "{out}");
    }

    #[test]
    fn folder_previews_use_media_inside_the_folder() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let d = tmpdir("folder-preview");
        let cache = d.join("cache");
        unsafe { std::env::set_var("XDG_CACHE_HOME", &cache) };
        let pics = d.join("Holiday");
        fs::create_dir_all(&pics).unwrap();
        let mut img = image::RgbImage::new(80, 40);
        for (x, y, p) in img.enumerate_pixels_mut() {
            *p = image::Rgb([(x % 255) as u8, (y % 255) as u8, 90]);
        }
        img.save(pics.join("beach.png")).unwrap();
        img.save(pics.join("sunset.jpg")).unwrap();
        img.save(pics.join("harbour.png")).unwrap();
        img.save(pics.join("dunes.jpg")).unwrap();
        fs::write(pics.join("notes.txt"), b"not media").unwrap();
        let nested = d.join("Album").join("Day 1");
        fs::create_dir_all(&nested).unwrap();
        img.save(nested.join("nested.png")).unwrap();
        let media = folder_preview_media(&pics);
        assert_eq!(media.len(), 4, "{media:?}");
        let nested_media = folder_preview_media(&d.join("Album"));
        assert_eq!(nested_media.len(), 1, "{nested_media:?}");
        let out = make_folder_preview(&pics).expect("folder with pictures should get a preview");
        assert!(out.is_file());
        let preview = image::open(&out).unwrap().to_rgba8();
        assert_eq!((preview.width(), preview.height()), (192, 144));
        let modified = fs::metadata(&pics).ok().and_then(|m| m.modified().ok());
        let slots = cached_folder_previews(&pics, modified);
        assert_eq!(slots.len(), 4, "{slots:?}");
        assert!(slots.first().is_some());
        let empty = d.join("Empty");
        fs::create_dir_all(&empty).unwrap();
        assert!(make_folder_preview(&empty).is_none());
        invalidate_folder_previews(&pics);
        assert!(cached_folder_previews(&pics, modified).is_empty(), "overwritten media must drop cached folder faces");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn pdf_and_short_video_previews_follow_the_source() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let d = tmpdir("preview-fresh");
        let cache = d.join("cache");
        unsafe { std::env::set_var("XDG_CACHE_HOME", &cache) };
        if which("pdftoppm").is_some() {
            let pdf = d.join("page.pdf");
            fs::write(
                &pdf,
                b"%PDF-1.1\n1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj\n2 0 obj<</Type/Pages/Kids[3 0 R]/Count 1>>endobj\n3 0 obj<</Type/Page/Parent 2 0 R/MediaBox[0 0 200 200]/Contents 4 0 R>>endobj\n4 0 obj<</Length 44>>stream\n0 0 0 RG 20 20 160 160 re S\nendstream\nendobj\ntrailer<</Root 1 0 R>>\n%%EOF\n",
            )
            .unwrap();
            let first = rich_preview(&pdf, false).image.expect("pdf preview");
            let first_m = fs::metadata(&first).unwrap().modified().unwrap();
            std::thread::sleep(std::time::Duration::from_millis(30));
            fs::write(
                &pdf,
                b"%PDF-1.1\n1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj\n2 0 obj<</Type/Pages/Kids[3 0 R]/Count 1>>endobj\n3 0 obj<</Type/Page/Parent 2 0 R/MediaBox[0 0 200 200]/Contents 4 0 R>>endobj\n4 0 obj<</Length 55>>stream\n0 0 1 RG 10 10 180 180 re f\nendstream\nendobj\ntrailer<</Root 1 0 R>>\n%%EOF\n",
            )
            .unwrap();
            let src_m = fs::metadata(&pdf).unwrap().modified().unwrap();
            let second = rich_preview(&pdf, false).image.expect("rewritten pdf preview");
            let second_m = fs::metadata(&second).unwrap().modified().unwrap();
            assert!(second_m >= src_m, "pdf preview cache must refresh after the source changes");
            assert!(second_m >= first_m);
        }
        if which("ffmpeg").is_some() {
            let src = d.join("trim.mp4");
            let ok = Command::new("ffmpeg")
                .args(["-y", "-v", "error", "-f", "lavfi", "-i", "color=c=blue:s=80x60:d=1", "-pix_fmt", "yuv420p"])
                .arg(&src)
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            if ok {
                let preview = rich_preview(&src, false).image.expect("a clip shorter than 3s should still preview");
                assert!(preview.is_file());
            }
        }
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn appimages_are_thumbnail_candidates() {
        assert_eq!(thumb_kind(Path::new("/tmp/Player.AppImage")), Some(ThumbKind::AppImage));
        assert_eq!(thumb_kind(Path::new("/tmp/player.appimage")), Some(ThumbKind::AppImage));
        assert!(thumb_kind(Path::new("/tmp/notes.txt")).is_none());
    }

    #[test]
    fn browsing_an_appimage_does_not_execute_it() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let d = tmpdir("appimage-exec");
        let old_home = std::env::var_os("HOME");
        let old_cache = std::env::var_os("XDG_CACHE_HOME");
        unsafe {
            std::env::set_var("HOME", &d);
            std::env::set_var("XDG_CACHE_HOME", d.join("cache"));
        }
        let marker = d.join("ran");
        let fake = d.join("test.AppImage");
        fs::write(
            &fake,
            format!("#!/bin/sh\necho ran > '{}'\n", marker.display()),
        )
        .unwrap();
        fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
        let _ = make_thumbnail(&fake);
        assert!(!marker.exists(), "opening a folder must not run a file named .AppImage");
        assert!(appimage_squashfs_offset(&fake).is_none());

        let real = Path::new("/home/six/Downloads/kfiles/dist/kfiles-x86_64-alpha.AppImage");
        if real.is_file() {
            assert!(appimage_squashfs_offset(real).is_some());
            let thumb = make_thumbnail(real).expect("a real AppImage icon should be readable without running it");
            assert!(thumb.is_file());
        }
        unsafe {
            match old_home {
                Some(v) => std::env::set_var("HOME", v),
                None => std::env::remove_var("HOME"),
            }
            match old_cache {
                Some(v) => std::env::set_var("XDG_CACHE_HOME", v),
                None => std::env::remove_var("XDG_CACHE_HOME"),
            }
        }
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn git_status_does_not_run_repo_defined_programs() {
        if which("git").is_none() {
            return;
        }
        let d = tmpdir("git-exec");
        let run = |args: &[&str]| {
            Command::new("git")
                .args(["-c", "user.name=kfiles", "-c", "user.email=kfiles@test", "-c", "commit.gpgsign=false"])
                .args(args)
                .current_dir(&d)
                .output()
                .unwrap()
        };
        assert!(run(&["init"]).status.success());
        fs::write(d.join("readme.txt"), "hi").unwrap();
        assert!(run(&["add", "readme.txt"]).status.success());
        assert!(run(&["commit", "-m", "init"]).status.success());
        let clean = git_snapshot(&d).expect("a normal repo should still report status");
        assert_eq!(clean.dirty, 0);

        let marker = d.join("hook-ran");
        let hook = d.join("hook.sh");
        fs::write(&hook, format!("#!/bin/sh\necho ran > '{}'\n", marker.display())).unwrap();
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(run(&["config", "core.fsmonitor", hook.to_str().unwrap()]).status.success());
        fs::write(d.join("readme.txt"), "changed").unwrap();
        let _ = git_snapshot(&d);
        assert!(!marker.exists(), "git status must not run core.fsmonitor");

        let filter_marker = d.join("filter-ran");
        let filter = d.join("filter.sh");
        fs::write(&filter, format!("#!/bin/sh\ncat\necho ran > '{}'\n", filter_marker.display())).unwrap();
        fs::set_permissions(&filter, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(run(&["config", "--unset", "core.fsmonitor"]).status.success());
        assert!(run(&["config", "filter.evil.clean", filter.to_str().unwrap()]).status.success());
        fs::write(d.join(".gitattributes"), "* filter=evil\n").unwrap();
        let _ = git_snapshot(&d);
        assert!(!filter_marker.exists(), "git status must not run a repo clean filter");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn archive_open_keeps_edits_and_failed_compress_removes_the_partial_file() {
        let d = tmpdir("archive-edit");
        fs::write(d.join("readme.txt"), b"hello archive").unwrap();
        let zip = d.join("sample.zip");
        let status = Command::new("zip").args(["-q"]).arg(&zip).arg("readme.txt").current_dir(&d).status();
        if status.map(|s| !s.success()).unwrap_or(true) {
            let _ = fs::remove_dir_all(&d);
            return;
        }
        let extracted = extract_archive_file(&zip, Path::new("readme.txt")).unwrap();
        let mode = fs::metadata(&extracted).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o644, "archive copies should be writable so edits can be saved");
        fs::write(&extracted, b"edited").unwrap();
        let again = extract_archive_file(&zip, Path::new("readme.txt")).unwrap();
        assert_eq!(fs::read_to_string(&again).unwrap(), "edited");
        replace_archive_member(&zip, Path::new("readme.txt"), &again).unwrap();
        let written = extract_archive_file(&zip, Path::new("readme.txt")).unwrap();
        assert_eq!(fs::read_to_string(written).unwrap(), "edited");

        let missing = d.join("missing.txt");
        let before: Vec<_> = fs::read_dir(&d).unwrap().map(|e| e.unwrap().file_name()).collect();
        let err = compress_as(&[missing], "zip");
        assert!(err.is_err());
        let after: Vec<_> = fs::read_dir(&d).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(before.len(), after.len(), "failed compression left a partial archive");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn xdg_user_dirs_support_localized_names() {
        let home = Path::new("/home/six");
        let raw = "XDG_DOWNLOAD_DIR=\"$HOME/Téléchargements\"\nXDG_DOCUMENTS_DIR=\"/data/docs\"\n# comment\n";
        let d = parse_user_dirs(raw, home);
        let get = |k: &str| d.iter().find(|(n, _)| n == k).unwrap().1.clone();
        assert_eq!(get("DOWNLOAD"), Path::new("/home/six/Téléchargements"));
        assert_eq!(get("DOCUMENTS"), Path::new("/data/docs"));
        assert_eq!(get("MUSIC"), Path::new("/home/six/Music"), "falls back to English");
    }

    #[test]
    fn lists_and_extracts_zip_members() {
        let d = tmpdir("archive");
        fs::create_dir_all(d.join("docs")).unwrap();
        fs::write(d.join("docs/readme.txt"), b"hello archive").unwrap();
        fs::write(d.join("root.txt"), b"root").unwrap();
        let zip = d.join("sample.zip");
        let status = Command::new("zip").args(["-qr"]).arg(&zip).arg("docs").arg("root.txt").current_dir(&d).status();
        if status.map(|s| !s.success()).unwrap_or(true) {
            return;
        }
        assert!(is_archive(&zip));
        let root = list_archive(&zip, Path::new(""), true).unwrap();
        let names: Vec<_> = root.iter().map(|e| e.name.to_string()).collect();
        assert!(names.iter().any(|n| n == "docs"));
        assert!(names.iter().any(|n| n == "root.txt"));
        let inner = list_archive(&zip, Path::new("docs"), true).unwrap();
        assert_eq!(inner.len(), 1);
        assert_eq!(inner[0].name.as_ref(), "readme.txt");
        let extracted = extract_archive_file(&zip, Path::new("docs/readme.txt")).unwrap();
        assert_eq!(fs::read_to_string(extracted).unwrap(), "hello archive");
        let preview = rich_preview(&zip, false);
        assert!(preview.text.unwrap_or_default().contains("root.txt"));
    }

    #[test]
    fn read_dir_sorts_folders_first_and_flags_thumbs() {
        let d = tmpdir("list");
        fs::create_dir(d.join("zdir")).unwrap();
        fs::write(d.join("b.txt"), "1").unwrap();
        fs::write(d.join("a.png"), "notreallyapng").unwrap();
        fs::write(d.join(".hidden"), "").unwrap();
        let mut v = read_dir(&d, false, true).unwrap();
        sort(&mut v, SortKey::Name, true, true, false);
        let names: Vec<_> = v.iter().map(|e| e.name.to_string()).collect();
        assert_eq!(names, ["zdir", "a.png", "b.txt"]);
        assert!(v[1].thumb_kind == Some(ThumbKind::Image));
        assert!(read_dir(&d, true, false).unwrap().len() == 4);
        sort(&mut v, SortKey::Name, true, false, false);
        assert_eq!(v[0].name.to_string(), "a.png");
        let mut hidden = read_dir(&d, true, false).unwrap();
        sort(&mut hidden, SortKey::Name, true, true, true);
        assert_eq!(hidden.last().map(|e| e.name.to_string()).as_deref(), Some(".hidden"));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn mediainfo_keeps_resolution_and_codecs() {
        let raw = "\
General
Format                                   : Matroska
Duration                                 : 7 min 12 s
Overall bit rate                         : 1 021 kb/s

Video #1
Format                                   : VP9
Width                                    : 1 920 pixels
Height                                   : 1 080 pixels
Frame rate                               : 30.000 FPS
Display aspect ratio                     : 16:9
Bit depth                                : 8 bits

Audio #1
Format                                   : Opus
Channel(s)                               : 2 channels
Sampling rate                            : 48.0 kHz
Bit depth                                : 32 bits
";
        let rows = parse_mediainfo(raw);
        let get = |k: &str| rows.iter().find(|(a, _)| a == k).map(|(_, v)| v.as_str());
        assert_eq!(get("Container"), Some("Matroska"));
        assert_eq!(get("Resolution"), Some("1920 × 1080"));
        assert_eq!(get("Video codec"), Some("VP9"));
        assert_eq!(get("Audio codec"), Some("Opus"));
        assert_eq!(get("Sample rate"), Some("48.0 kHz"));
        assert_eq!(get("Bit depth"), Some("8 bits"));
        let sections = parse_mediainfo_sections(raw);
        assert_eq!(sections[0].0, "General");
        assert_eq!(sections[0].1[0], ("Format".into(), "Matroska".into()));
        assert_eq!(sections[1].0, "Video #1");
        assert_eq!(sections[1].1.iter().find(|(k, _)| k == "Width").map(|(_, v)| v.as_str()), Some("1 920 pixels"));
        assert_eq!(sections[2].0, "Audio #1");
    }

    #[test]
    fn remote_uris_match_gvfs_mounts() {
        assert!(is_remote_uri("smb://nas/media"));
        assert!(is_remote_uri("sftp://six@box/home"));
        assert!(!is_remote_uri("/home/six"));
        assert!(gvfs_matches("smb-share:server=nas,share=media", "smb", "nas", None, Some("media")));
        assert!(!gvfs_matches("smb-share:server=other,share=media", "smb", "nas", None, Some("media")));
        assert_eq!(uri_from_gvfs("smb-share:server=nas,share=media").as_deref(), Some("smb://nas/media"));
        assert_eq!(uri_from_gvfs("sftp:host=box,user=six").as_deref(), Some("sftp://six@box"));
    }

    #[test]
    fn display_name_hides_extensions_but_keeps_dotfiles() {
        assert_eq!(display_name("photo.jpg", false, false), "photo");
        assert_eq!(display_name("photo.jpg", false, true), "photo.jpg");
        assert_eq!(display_name("folder", true, false), "folder");
        assert_eq!(display_name(".bashrc", false, false), ".bashrc");
        assert_eq!(display_name("archive.tar.gz", false, false), "archive.tar");
    }

    #[test]
    fn relative_dates_use_short_phrases() {
        let now = SystemTime::now();
        assert_eq!(format_when(now, true), "Just now");
        let older = now - std::time::Duration::from_secs(3 * 3600);
        assert_eq!(format_when(older, true), "3 h ago");
        assert!(format_when(older, false).contains('-'));
    }

    #[test]
    fn colour_icons_are_not_treated_as_masks() {
        let action = r##"<svg><style>.ColorScheme-Text { color: #fcfcfc; }</style><path style="fill:currentColor" class="ColorScheme-Text"/></svg>"##;
        let emblem = r##"<svg><style>.ColorScheme-Text { color: #fcfcfc; }</style><rect fill="#7f8c8d"/><path style="fill:currentColor" class="ColorScheme-Text"/><g fill="#fff"/></svg>"##;
        let terminal = r##"<svg><rect style="fill:url(#a)"/><stop stop-color="#292c2f"/></svg>"##;
        assert!(svg_text_is_monochrome(action));
        assert!(!svg_text_is_monochrome(emblem));
        assert!(!svg_text_is_monochrome(terminal));
    }

    #[test]
    fn custom_tags_and_folder_icons_and_archive_adds() {
        assert!(valid_tag_name("Work"));
        assert!(!valid_tag_name("") && !valid_tag_name("a,b"));
        assert_ne!(tag_color("Work"), tag_color("Red"));

        let d = tmpdir("folder-icon");
        let folder = d.join("pics");
        fs::create_dir(&folder).unwrap();
        let icon = d.join("mark.png");
        fs::write(&icon, b"not-a-real-png").unwrap();
        set_folder_icon(&folder, &icon).unwrap();
        assert!(folder_icon_spec(&folder).unwrap().ends_with("mark.png"));
        clear_folder_icon(&folder).unwrap();
        assert!(folder_icon_spec(&folder).is_none());

        fs::write(folder.join("a.txt"), "aaaa").unwrap();
        fs::write(d.join("b.txt"), "bb").unwrap();
        let usage = folder_usage(&d);
        assert!(usage.iter().any(|(name, size)| name == "pics" && *size == 4));

        if has_tool("zip") || has_tool("bsdtar") {
            let zip = compress_as(&[d.join("b.txt")], "zip").unwrap();
            fs::write(d.join("c.txt"), "ccc").unwrap();
            add_to_archive(&zip, Path::new(""), &[d.join("c.txt")]).unwrap();
            let names = list_archive(&zip, Path::new(""), true).unwrap().into_iter().map(|e| e.name.to_string()).collect::<Vec<_>>();
            assert!(names.iter().any(|n| n == "c.txt"), "{names:?}");
        }

        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn dropping_files_onto_an_archive_keeps_the_originals() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let d = tmpdir("archive-drop");
        unsafe { std::env::set_var("XDG_DATA_HOME", d.join("data")) };
        fs::write(d.join("keep.txt"), "keep").unwrap();
        fs::write(d.join("inside.txt"), "inside").unwrap();
        let zip = d.join("box.zip");
        let status = Command::new("zip").args(["-q"]).arg(&zip).arg("inside.txt").current_dir(&d).status();
        if status.map(|s| !s.success()).unwrap_or(true) {
            let _ = fs::remove_dir_all(&d);
            return;
        }
        drop_into_archive(&zip, Path::new(""), &[d.join("keep.txt")]).unwrap();
        assert_eq!(fs::read_to_string(d.join("keep.txt")).unwrap(), "keep");
        assert!(!trash_files_dir().join("keep.txt").exists(), "drop moved the original to Trash");
        let names = list_archive(&zip, Path::new(""), true).unwrap().into_iter().map(|e| e.name.to_string()).collect::<Vec<_>>();
        assert!(names.iter().any(|n| n == "keep.txt"), "{names:?}");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn name_pattern_selects_globs_and_substrings() {
        assert!(name_matches("*.mp4", "clip.MP4"));
        assert!(name_matches("*.mp4", "holiday.mp4"));
        assert!(!name_matches("*.mp4", "clip.mkv"));
        assert!(name_matches("photo?.jpg", "photo1.jpg"));
        assert!(!name_matches("photo?.jpg", "photo12.jpg"));
        assert!(name_matches("report", "Q3-Report.pdf"));
        assert!(!name_matches("", "anything"));
        assert!(name_matches("*", "anything"));
    }

    #[test]
    fn merge_move_undo_keeps_destination_files() {
        let d = tmpdir("merge-undo");
        let src = d.join("src/Photos");
        let dst = d.join("dst/Photos");
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(&dst).unwrap();
        fs::write(src.join("new.txt"), "new").unwrap();
        fs::write(dst.join("old.txt"), "old").unwrap();
        let t = transfer_with(&[d.join("src/Photos")], &d.join("dst"), true, Conflict::Replace, &OpProgress::default());
        assert!(t.error.is_none(), "{:?}", t.error);
        assert!(dst.join("new.txt").exists() && dst.join("old.txt").exists());
        assert!(!src.exists());
        perform_undo(Undo::MovedOver { pairs: t.moved.clone(), displaced: t.displaced.clone() }).unwrap();
        assert_eq!(fs::read_to_string(dst.join("old.txt")).unwrap(), "old");
        assert!(!dst.join("new.txt").exists());
        assert_eq!(fs::read_to_string(src.join("new.txt")).unwrap(), "new");
        perform_redo(Undo::MovedOver { pairs: t.moved, displaced: t.displaced }).unwrap();
        assert!(dst.join("new.txt").exists() && dst.join("old.txt").exists());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn merge_move_undo_restores_a_replaced_file_and_keeps_the_rest() {
        let d = tmpdir("merge-undo-replace");
        let src = d.join("src/Photos");
        let dst = d.join("dst/Photos");
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(&dst).unwrap();
        fs::write(src.join("same.txt"), "from-src").unwrap();
        fs::write(src.join("new.txt"), "new").unwrap();
        fs::write(dst.join("same.txt"), "from-dst").unwrap();
        fs::write(dst.join("keep.txt"), "keep").unwrap();
        let t = transfer_with(&[d.join("src/Photos")], &d.join("dst"), true, Conflict::Replace, &OpProgress::default());
        assert!(t.error.is_none(), "{:?}", t.error);
        assert_eq!(fs::read_to_string(dst.join("same.txt")).unwrap(), "from-src");
        perform_undo(Undo::MovedOver { pairs: t.moved.clone(), displaced: t.displaced.clone() }).unwrap();
        assert_eq!(fs::read_to_string(dst.join("same.txt")).unwrap(), "from-dst");
        assert_eq!(fs::read_to_string(dst.join("keep.txt")).unwrap(), "keep");
        assert_eq!(fs::read_to_string(src.join("same.txt")).unwrap(), "from-src");
        assert_eq!(fs::read_to_string(src.join("new.txt")).unwrap(), "new");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn bulk_rename_undo_puts_every_original_name_back() {
        let d = tmpdir("bulk-undo");
        let a = d.join("a.txt");
        let b = d.join("b.txt");
        fs::write(&a, "a").unwrap();
        fs::write(&b, "b").unwrap();
        let pairs = bulk_rename(&[a.clone(), b.clone()], "n{n}.txt").unwrap();
        assert!(d.join("n1.txt").exists() && d.join("n2.txt").exists());
        perform_undo(Undo::Renames(pairs)).unwrap();
        assert_eq!(fs::read_to_string(&a).unwrap(), "a");
        assert_eq!(fs::read_to_string(&b).unwrap(), "b");
        assert!(!d.join("n1.txt").exists() && !d.join("n2.txt").exists());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn restore_refuses_to_overwrite_and_keeps_the_trash_payload() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let d = tmpdir("restore-clash");
        unsafe { std::env::set_var("XDG_DATA_HOME", d.join("data")) };
        let original = d.join("notes.txt");
        fs::write(&original, "trashed").unwrap();
        trash::delete(&original).unwrap();
        fs::write(&original, "newer").unwrap();
        let listed = list_trash();
        let entry = listed.iter().find(|e| e.path.file_name().is_some_and(|n| n.to_string_lossy().starts_with("notes.txt"))).expect("trashed notes");
        let err = restore_trash_ids(&[entry.trash_id.clone().unwrap()]).unwrap_err();
        assert!(!err.is_empty(), "{err}");
        assert_eq!(fs::read_to_string(&original).unwrap(), "newer");
        assert!(entry.path.exists(), "trash payload should stay put when restore fails");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn symlink_folder_copy_into_itself_is_refused() {
        let d = tmpdir("symlink-loop");
        let photos = d.join("Photos");
        fs::create_dir(&photos).unwrap();
        fs::write(photos.join("a.txt"), "a").unwrap();
        std::os::unix::fs::symlink(&photos, photos.join("loop")).unwrap();
        let t = transfer_with(&[photos.clone()], &photos, false, Conflict::KeepBoth, &OpProgress::default());
        assert!(t.error.is_some());
        let nested = fs::read_dir(&photos).unwrap().count();
        assert!(nested < 10, "copy recursed into {nested} entries");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn replace_copy_can_be_redone() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let d = tmpdir("replace-redo");
        unsafe { std::env::set_var("XDG_DATA_HOME", d.join("data")) };
        let src = d.join("src");
        let dst = d.join("dst");
        fs::create_dir(&src).unwrap();
        fs::create_dir(&dst).unwrap();
        fs::write(src.join("note.txt"), "new").unwrap();
        fs::write(dst.join("note.txt"), "old").unwrap();
        let t = transfer_with(&[src.join("note.txt")], &dst, false, Conflict::Replace, &OpProgress::default());
        assert!(t.error.is_none(), "{:?}", t.error);
        assert_eq!(fs::read_to_string(dst.join("note.txt")).unwrap(), "new");
        let undo = Undo::CopiedOver { created: t.created.clone(), displaced: t.displaced.clone() };
        let (undone, _) = perform_undo(undo).unwrap();
        assert_eq!(fs::read_to_string(dst.join("note.txt")).unwrap(), "old");
        std::thread::sleep(std::time::Duration::from_millis(1100));
        perform_redo(undone).unwrap();
        assert_eq!(fs::read_to_string(dst.join("note.txt")).unwrap(), "new");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn fifo_copy_fails_instead_of_hanging() {
        let d = tmpdir("fifo");
        let fifo = d.join("pipe");
        let status = Command::new("mkfifo").arg(&fifo).status().unwrap();
        assert!(status.success());
        let err = copy_recursive(&fifo, &d.join("pipe-copy")).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn partial_undo_can_be_retried() {
        let d = tmpdir("partial-undo");
        fs::write(d.join("a.txt"), "a").unwrap();
        fs::write(d.join("b.txt"), "b").unwrap();
        let dest = d.join("dest");
        fs::create_dir(&dest).unwrap();
        let t = transfer_with(&[d.join("a.txt"), d.join("b.txt")], &dest, true, Conflict::Replace, &OpProgress::default());
        assert!(t.error.is_none());
        // Pretend the first item was already undone, then undo the whole move again.
        fs::rename(dest.join("a.txt"), d.join("a.txt")).unwrap();
        perform_undo(Undo::Moved(t.moved)).unwrap();
        assert!(d.join("a.txt").exists() && d.join("b.txt").exists());
        assert!(!dest.join("a.txt").exists() && !dest.join("b.txt").exists());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn trash_restore_and_purge_match_the_selected_entry() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let d = tmpdir("trash-id");
        unsafe { std::env::set_var("XDG_DATA_HOME", d.join("data")) };
        let a = d.join("one");
        let b = d.join("two");
        fs::create_dir_all(&a).unwrap();
        fs::create_dir_all(&b).unwrap();
        fs::write(a.join("notes.txt"), "one").unwrap();
        fs::write(b.join("notes.txt"), "two").unwrap();
        trash::delete(a.join("notes.txt")).unwrap();
        trash::delete(b.join("notes.txt")).unwrap();
        let files = trash_files_dir();
        let mut names: Vec<_> = fs::read_dir(&files).unwrap().map(|e| e.unwrap().path()).collect();
        names.retain(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("notes.txt")));
        names.sort();
        assert_eq!(names.len(), 2, "trash files: {names:?}");
        let second = names.iter().find(|p| p.file_name().unwrap() != "notes.txt").cloned().unwrap_or_else(|| names[1].clone());
        restore_trash_paths(&[second.clone()]).unwrap();
        let restored_one = a.join("notes.txt").exists();
        let restored_two = b.join("notes.txt").exists();
        assert!(restored_one ^ restored_two, "restored one={restored_one} two={restored_two}");
        let leftover = names.iter().find(|p| p.exists()).cloned().unwrap();
        let listed = list_trash();
        let entry = listed.iter().find(|e| e.path == leftover).expect("trash view lists the payload");
        assert!(entry.trash_id.is_some());
        assert!(!entry.origin.is_empty());
        restore_trash_ids(&[entry.trash_id.clone().unwrap()]).unwrap();
        assert!(a.join("notes.txt").exists() || b.join("notes.txt").exists());
        let leftover = names.iter().find(|p| p.exists()).cloned();
        if let Some(leftover) = leftover {
            delete_permanently(&[leftover.clone()]).unwrap();
            assert!(!leftover.exists());
            let info = d.join("data/Trash/info").join(format!("{}.trashinfo", leftover.file_name().unwrap().to_string_lossy()));
            assert!(!info.exists(), "trashinfo left behind");
        }
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn merge_review_and_newer_replace_and_verify_copy() {
        let d = tmpdir("merge-review");
        let src = d.join("src");
        let dest = d.join("dest");
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(&dest).unwrap();
        fs::write(src.join("new.txt"), "new").unwrap();
        fs::write(src.join("same.txt"), "same").unwrap();
        fs::write(dest.join("same.txt"), "same").unwrap();
        fs::write(src.join("old.txt"), "incoming").unwrap();
        fs::write(dest.join("old.txt"), "kept").unwrap();
        let rows = plan_merge(&[src.join("new.txt"), src.join("same.txt"), src.join("old.txt")], &dest);
        assert!(rows.iter().any(|r| r.name == "new.txt" && r.kind == "New"));
        assert!(rows.iter().any(|r| r.name == "old.txt" && r.kind == "Replace"));

        let older = dest.join("old.txt");
        let newer_src = src.join("old.txt");
        let past = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000);
        let future = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(2_000);
        fs::File::options().write(true).open(&older).unwrap().set_modified(future).unwrap();
        fs::File::options().write(true).open(&newer_src).unwrap().set_modified(past).unwrap();
        let t = transfer_with(&[newer_src], &dest, false, Conflict::Newer, &OpProgress::default());
        assert!(t.error.is_none(), "{:?}", t.error);
        assert_eq!(fs::read_to_string(dest.join("old.txt")).unwrap(), "kept");

        let prog = OpProgress::default();
        prog.verify.store(true, std::sync::atomic::Ordering::Relaxed);
        let t = transfer_with(&[src.join("new.txt")], &dest, false, Conflict::KeepBoth, &prog);
        assert!(t.error.is_none(), "{:?}", t.error);
        assert_eq!(fs::read_to_string(dest.join("new.txt")).unwrap(), "new");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn toolbar_icons_resolve_for_rename_split_and_settings() {
        init_icon_theme();
        for name in ["edit-rename", "view-split-left-right", "configure", "edit-cut"] {
            let found = lookup_icon(&[format!("{name}-symbolic"), name.to_string()]);
            assert!(found.is_some(), "missing toolbar icon {name}");
        }
    }

    #[test]
    fn context_and_settings_icons_resolve_with_breeze_fallbacks() {
        init_icon_theme();
        for name in [
            "edit-rename",
            "archive-insert",
            "view-sort",
            "view-list-icons",
            "view-filter",
            "edit-select-invert",
            "view-list-details",
            "edit",
            "configure",
        ] {
            let found = lookup_icon(&[format!("{name}-symbolic"), name.to_string()]);
            assert!(found.is_some(), "missing icon {name}");
            let png = display_icon(found.as_ref().unwrap(), 48, Some(0xf2f2f2));
            let bytes = fs::read(&png).unwrap_or_default();
            assert!(bytes.starts_with(b"\x89PNG"), "{name} did not rasterize");
            let img = image::load_from_memory(&bytes).unwrap().to_rgba8();
            let opaque = img.pixels().filter(|p| p[3] > 20).count();
            assert!(opaque > 20, "{name} rasterized blank ({opaque} opaque pixels)");
        }
    }

    #[test]
    fn fluent_symbolic_menu_icons_tint_to_light_theme_text() {
        let cut = r##"<svg width="16" height="16"><path d="M1 1h4v4H1z" fill="#dedede"/></svg>"##;
        let filter = r##"<svg><g color='#dedede'><path d='M0 0h2v2H0z' fill='#dedede'/></g></svg>"##;
        let invert = r##"<svg><path d="M0 0h2v2H0z" style="fill:#dedede;fill-opacity:1"/></svg>"##;
        let properties = r##"<svg><path color="#000000" fill="#dedede" d="M0 0h2v2H0z"/><path fill="#dedede" d="M3 3h2v2H3z"/></svg>"##;
        let colour = r##"<svg><rect fill="#7f8c8d"/><path fill="#ffffff"/></svg>"##;
        assert!(svg_text_is_single_paint(cut));
        assert!(svg_text_is_single_paint(filter));
        assert!(svg_text_is_single_paint(invert));
        assert!(svg_text_is_single_paint(properties));
        assert!(!svg_text_is_single_paint(colour));

        init_icon_theme();
        for name in ["edit-cut", "edit-paste", "view-filter", "edit-select-invert", "document-properties"] {
            let found = lookup_icon(&[format!("{name}-symbolic"), name.to_string()]);
            assert!(found.is_some(), "missing icon {name}");
            let found = found.unwrap();
            assert!(
                svg_is_monochrome(&found) || svg_uses_theme_paint(&found) || svg_is_single_paint(&found),
                "{name} keeps a baked theme colour"
            );
            let png = display_icon(&found, 48, Some(0x232627));
            let bytes = fs::read(&png).unwrap_or_default();
            assert!(bytes.starts_with(b"\x89PNG"), "{name} did not rasterize");
            let img = image::load_from_memory(&bytes).unwrap().to_rgba8();
            let ink: Vec<_> = img.pixels().filter(|p| p[3] > 20).collect();
            assert!(ink.len() > 20, "{name} rasterized blank");
            let avg = ink.iter().map(|p| p[0] as u32).sum::<u32>() / ink.len() as u32;
            assert!(avg < 80, "{name} stayed light on a light theme (avg {avg})");
        }
    }

    #[test]
    fn fluent_toolbar_icon_rasterizes_as_a_window_not_a_blob() {
        let src = Path::new("/usr/share/icons/Fluent-dark/22/actions/system-run.svg");
        if !src.is_file() {
            return;
        }
        let png = raster_svg(src, 44, Some(0xf2f2f2)).expect("system-run should rasterize");
        assert!(png.starts_with(b"\x89PNG"));
        let out = std::env::temp_dir().join("kfiles-system-run.png");
        fs::write(&out, &png).unwrap();
        let img = image::load_from_memory(&png).unwrap().to_rgba8();
        let opaque = img.pixels().filter(|p| p[3] > 20).count();
        assert!(opaque > 80 && opaque < 44 * 44 / 2, "unexpected coverage {opaque}");
        // The play triangle sits in the middle; a garbled gear filled the corners.
        let corner = img.get_pixel(2, 2)[3];
        assert!(corner < 20, "corner should stay empty, alpha {corner}");
    }

    /// 5,000 existing Trash receipts and 100 files. Prints the time spent in
    /// displace, clear, and record so a full Trash listing per file stays visible.
    #[test]
    fn trash_batch_with_five_thousand_existing_items() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let d = tmpdir("trash-bench");
        unsafe { std::env::set_var("XDG_DATA_HOME", d.join("data")) };
        let info = d.join("data/Trash/info");
        let files = d.join("data/Trash/files");
        fs::create_dir_all(&info).unwrap();
        fs::create_dir_all(&files).unwrap();
        for i in 0..5_000 {
            let name = format!("old-{i:04}.txt");
            fs::write(files.join(&name), b"old").unwrap();
            fs::write(
                info.join(format!("{name}.trashinfo")),
                format!("[Trash Info]\nPath=/tmp/seed/{name}\nDeletionDate=2020-01-01T00:00:00\n"),
            )
            .unwrap();
        }
        // Two older receipts for one path, so Redo must keep the exact entry.
        let shared = d.join("shared");
        fs::create_dir_all(&shared).unwrap();
        fs::write(shared.join("note.txt"), "first").unwrap();
        trash::delete(shared.join("note.txt")).unwrap();
        fs::write(shared.join("note.txt"), "second").unwrap();
        trash::delete(shared.join("note.txt")).unwrap();

        let src = d.join("src");
        let dst = d.join("dst");
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(&dst).unwrap();
        for i in 0..100 {
            fs::write(src.join(format!("f{i}.txt")), "new").unwrap();
            fs::write(dst.join(format!("f{i}.txt")), "old").unwrap();
        }
        let sources: Vec<_> = (0..100).map(|i| src.join(format!("f{i}.txt"))).collect();
        let started = Instant::now();
        let replaced = transfer_with(&sources, &dst, false, Conflict::Replace, &OpProgress::default());
        let displace_ms = started.elapsed().as_secs_f64() * 1000.0;
        assert!(replaced.error.is_none(), "{:?}", replaced.error);
        assert_eq!(fs::read_to_string(dst.join("f0.txt")).unwrap(), "new");

        let started = Instant::now();
        let (undone, _) = perform_undo(Undo::CopiedOver { created: replaced.created.clone(), displaced: replaced.displaced.clone() }).unwrap();
        let clear_ms = started.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(fs::read_to_string(dst.join("f0.txt")).unwrap(), "old");

        let fresh = d.join("fresh");
        fs::create_dir_all(&fresh).unwrap();
        let copied = transfer_with(&sources, &fresh, false, Conflict::KeepBoth, &OpProgress::default());
        assert!(copied.error.is_none(), "{:?}", copied.error);
        let started = Instant::now();
        perform_undo(Undo::Copied(copied.created.clone())).unwrap();
        let record_ms = started.elapsed().as_secs_f64() * 1000.0;
        assert!(!fresh.join("f0.txt").exists());

        std::thread::sleep(std::time::Duration::from_millis(1100));
        perform_redo(undone).unwrap();
        assert_eq!(fs::read_to_string(dst.join("f99.txt")).unwrap(), "new");
        eprintln!("trash bench existing=5000 files=100 displace_ms={displace_ms:.1} clear_ms={clear_ms:.1} record_ms={record_ms:.1}");
        let _ = fs::remove_dir_all(&d);
    }
}


// ----------------------------------------------------------------------------------------------
// Home page and recent files
// ----------------------------------------------------------------------------------------------

/// The start page is a virtual location, shown instead of a folder listing.
/// Linux file managers call this overview Computer, the same way Recycle Bin is Trash.
pub fn home_page() -> PathBuf {
    PathBuf::from("::home")
}

pub fn start_page_label() -> &'static str {
    "Computer"
}

/// Sidebar, tabs and breadcrumbs use the login name for the personal folder.
pub fn personal_folder_label() -> String {
    std::env::var("USER").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "Personal folder".into())
}

/// The Computer page is not a folder. File actions there use the personal folder,
/// and disk space is the root filesystem.
pub fn action_dir(path: &Path) -> PathBuf {
    if is_home_page(path) { home_dir() } else { path.to_path_buf() }
}

pub fn desktop_dir() -> Option<PathBuf> {
    user_dirs().iter().find(|(k, _)| k == "DESKTOP").map(|(_, p)| p.clone())
}

pub fn is_desktop_dir(path: &Path) -> bool {
    desktop_dir().as_ref() == Some(&path.to_path_buf())
}

pub fn is_home_page(p: &Path) -> bool {
    p.as_os_str() == "::home"
}

pub fn parent_of(p: &Path) -> Option<PathBuf> {
    if is_home_page(p) {
        return None;
    }
    p.parent().map(Path::to_path_buf).filter(|x| !x.as_os_str().is_empty())
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() + 0 && i + 2 <= b.len() - 1 + 0 {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn own_recent_file() -> PathBuf {
    config_dir().join("recent")
}

/// Remembers a file the user opened from this app.
pub fn record_recent(path: &Path) {
    let _ = fs::create_dir_all(config_dir());
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let mut lines: Vec<String> = fs::read_to_string(own_recent_file())
        .unwrap_or_default()
        .lines()
        .filter(|l| l.split_once('\t').map(|(_, p)| Path::new(p) != path).unwrap_or(false))
        .map(str::to_string)
        .collect();
    lines.push(format!("{now}\t{}", path.display()));
    if lines.len() > 100 {
        lines.drain(..lines.len() - 100);
    }
    let _ = fs::write(own_recent_file(), lines.join("\n") + "\n");
    crate::desktop::record_shared_recent(path);
}

fn xbel_files(raw: &str) -> Vec<(u64, PathBuf)> {
    let mut out = Vec::new();
    for chunk in raw.split("<bookmark ").skip(1) {
        let head = chunk.split('>').next().unwrap_or("");
        let attr = |name: &str| -> Option<&str> {
            let key = format!("{name}=\"");
            let at = head.find(&key)? + key.len();
            head[at..].split('"').next()
        };
        let Some(href) = attr("href").and_then(|h| h.strip_prefix("file://")) else { continue };
        let ts = attr("modified")
            .or_else(|| attr("visited"))
            .and_then(|m| chrono::DateTime::parse_from_rfc3339(m).ok())
            .map(|d| d.timestamp().max(0) as u64)
            .unwrap_or(0);
        out.push((ts, PathBuf::from(percent_decode(href))));
    }
    out
}

/// Recently used files from this app, GTK/Qt (`recently-used.xbel`) and KDE (`RecentDocuments`).
pub fn recent_files(limit: usize) -> Vec<Entry> {
    let mut found: Vec<(u64, PathBuf)> = Vec::new();
    for line in fs::read_to_string(own_recent_file()).unwrap_or_default().lines() {
        if let Some((ts, p)) = line.split_once('\t') {
            found.push((ts.parse().unwrap_or(0), PathBuf::from(p)));
        }
    }
    let data = data_dirs().remove(0);
    if let Ok(raw) = fs::read_to_string(data.join("recently-used.xbel")) {
        found.extend(xbel_files(&raw));
    }
    if let Ok(rd) = fs::read_dir(data.join("RecentDocuments")) {
        for e in rd.flatten() {
            let Ok(raw) = fs::read_to_string(e.path()) else { continue };
            let Some(url) = raw.lines().find_map(|l| l.strip_prefix("URL=")) else { continue };
            let Some(path) = url.trim().strip_prefix("file://") else { continue };
            let ts = e.metadata().ok().and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok()).map(|d| d.as_secs()).unwrap_or(0);
            found.push((ts, PathBuf::from(percent_decode(path))));
        }
    }
    found.sort_by(|a, b| b.0.cmp(&a.0));
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for (_, p) in found {
        if !seen.insert(p.clone()) {
            continue;
        }
        let Ok(meta) = fs::metadata(&p) else { continue };
        if meta.is_dir() {
            continue;
        }
        let mut e = make_entry(p.clone(), Some(meta), false, false);
        e.subtitle = p.parent().map(|d| d.display().to_string()).unwrap_or_default().into();
        out.push(e);
        if out.len() >= limit {
            break;
        }
    }
    out
}


// ----------------------------------------------------------------------------------------------
// Display names
// ----------------------------------------------------------------------------------------------

/// Control characters (newlines, tabs...) in file names would break row layouts.
pub fn clean_name(s: &str) -> String {
    s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect()
}

/// Rough display width: wide (CJK, emoji) characters count double.
pub fn char_units(c: char) -> usize {
    let u = c as u32;
    let wide = (0x1100..=0x115F).contains(&u)
        || (0x2E80..=0xA4CF).contains(&u)
        || (0xAC00..=0xD7A3).contains(&u)
        || (0xF900..=0xFAFF).contains(&u)
        || (0xFE30..=0xFE6F).contains(&u)
        || (0xFF00..=0xFF60).contains(&u)
        || (0xFFE0..=0xFFE6).contains(&u)
        || (0x1F300..=0x1FAFF).contains(&u);
    if wide { 2 } else { 1 }
}

pub fn text_units(s: &str) -> usize {
    s.chars().map(char_units).sum()
}

/// Splits a name over two lines for icon view: the first line breaks at a natural boundary and the
/// second is elided in the middle, so the extension is always visible and nothing needs wrapping.
pub fn split_two_lines(name: &str, per_line: usize) -> (String, String) {
    if text_units(name) <= per_line {
        return (name.to_string(), String::new());
    }
    let (mut used, mut cut, mut last_break) = (0, 0, None);
    for (i, c) in name.char_indices() {
        let w = char_units(c);
        if used + w > per_line {
            break;
        }
        used += w;
        cut = i + c.len_utf8();
        if matches!(c, ' ' | '-' | '_' | '(') && used * 10 >= per_line * 5 {
            last_break = Some(cut);
        }
    }
    let split = last_break.unwrap_or(cut);
    (name[..split].trim_end().to_string(), elide_middle(name[split..].trim_start(), per_line))
}

/// Shortens a path from the middle so the last folder stays visible.
pub fn elide_path(path: &str, max_units: usize) -> String {
    if text_units(path) <= max_units {
        return path.to_string();
    }
    let last = path.rsplit('/').next().unwrap_or(path);
    let last_units = text_units(last);
    if last_units + 2 >= max_units {
        return elide_middle(path, max_units);
    }
    let head_budget = max_units.saturating_sub(last_units + 1).max(1);
    let mut head = String::new();
    let mut used = 0;
    for c in path.chars() {
        if used + char_units(c) > head_budget {
            break;
        }
        used += char_units(c);
        head.push(c);
    }
    format!("{head}…{last}")
}

/// Shortens `name` to roughly `max_units`, cutting in the middle so the extension stays visible.
pub fn elide_middle(name: &str, max_units: usize) -> String {
    if text_units(name) <= max_units {
        return name.to_string();
    }
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 && name.len() - i <= 9 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    let budget = max_units.saturating_sub(text_units(ext) + 1).max(4);
    let tail_budget = if ext.is_empty() { budget / 3 } else if budget > 10 { 4 } else { 0 };
    let head_budget = budget - tail_budget;
    let mut head = String::new();
    let mut used = 0;
    for c in stem.chars() {
        if used + char_units(c) > head_budget {
            break;
        }
        used += char_units(c);
        head.push(c);
    }
    let mut tail: Vec<char> = Vec::new();
    let mut used = 0;
    for c in stem.chars().rev() {
        if used + char_units(c) > tail_budget {
            break;
        }
        used += char_units(c);
        tail.push(c);
    }
    tail.reverse();
    let tail: String = tail.into_iter().collect();
    format!("{head}…{tail}{ext}")
}
