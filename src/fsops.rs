//! Linux-native backend: directory model, icon themes, freedesktop thumbnails and tags (xattr),
//! mounted drives, file operations (copy/move/trash/undo), search, archives, properties.

use std::{
    cmp::Ordering,
    collections::HashMap,
    fs, io::{self, Read},
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc, LazyLock, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering as AtomicOrdering},
    },
    time::{Instant, SystemTime},
};

use chrono::{DateTime, Local};
use gpui::SharedString;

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
        if !show_hidden && item.file_name().to_string_lossy().starts_with('.') {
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

// ----------------------------------------------------------------------------------------------
// Icons (freedesktop icon theme) and thumbnails (freedesktop thumbnail cache)
// ----------------------------------------------------------------------------------------------

static ICON_THEME: OnceLock<String> = OnceLock::new();
static ICON_CACHE: LazyLock<Mutex<HashMap<String, Option<Arc<Path>>>>> = LazyLock::new(Default::default);

/// KDE's configured icon theme, then GTK's, then hicolor.
pub fn init_icon_theme() {
    let from_kde = fs::read_to_string(home_dir().join(".config/kdeglobals")).ok().and_then(|s| {
        let mut in_icons = false;
        for line in s.lines() {
            if line.starts_with('[') {
                in_icons = line.trim() == "[Icons]";
            } else if in_icons {
                if let Some(v) = line.strip_prefix("Theme=") {
                    return Some(v.trim().to_string());
                }
            }
        }
        None
    });
    let theme = from_kde
        .or_else(crate::desktop::gnome_icon_theme)
        .or_else(freedesktop_icons::default_theme_gtk)
        .unwrap_or_else(|| "hicolor".into());
    let _ = ICON_THEME.set(theme);
}

pub fn icon_for_path(path: &Path) -> Option<Arc<Path>> {
    resolve_icon(path, path.is_dir())
}

/// Largest canvas we ask GPUI to rasterize theme SVGs onto. Grid icons go up to 160 px,
/// and many Breeze files declare a 16–32 px width even when the artwork is detailed.
const ICON_CANVAS: u32 = 192;

/// Write a bundled monochrome SVG into the icon cache and return the prepared path.
pub fn bundled_icon(name: &str, svg: &str) -> Option<Arc<Path>> {
    let dir = cache_dir().join("icons");
    let _ = fs::create_dir_all(&dir);
    let raw = dir.join(format!("{name}.svg"));
    if fs::read_to_string(&raw).ok().as_deref() != Some(svg) {
        fs::write(&raw, svg).ok()?;
    }
    Some(Arc::from(prepare_icon(&raw).as_path()))
}

pub fn lookup_icon(names: &[String]) -> Option<Arc<Path>> {
    let key = names.join("|");
    if let Some(hit) = ICON_CACHE.lock().ok()?.get(&key) {
        return hit.clone();
    }
    let theme = ICON_THEME.get().map(String::as_str).unwrap_or("hicolor");
    let found = names.iter().find_map(|n| {
        freedesktop_icons::lookup(n).with_size(256).force_svg().with_theme(theme).with_cache().find()
    });
    let found: Option<Arc<Path>> = found.map(|p| Arc::from(prepare_icon(p.as_path()).as_path()));
    if let Ok(mut c) = ICON_CACHE.lock() {
        c.insert(key, found.clone());
    }
    found
}

/// Breeze action icons paint with `currentColor`. Those should be drawn as a tinted mask.
/// Colour drawings can mention `currentColor` for one stroke and still carry their own fills.
pub fn svg_is_monochrome(path: &Path) -> bool {
    static CACHE: LazyLock<Mutex<HashMap<PathBuf, bool>>> = LazyLock::new(Default::default);
    if let Some(hit) = CACHE.lock().ok().and_then(|c| c.get(path).copied()) {
        return hit;
    }
    let mono = fs::read_to_string(path).map(|text| svg_text_is_monochrome(&text)).unwrap_or(false);
    if let Ok(mut cache) = CACHE.lock() {
        cache.insert(path.to_path_buf(), mono);
    }
    mono
}

fn svg_text_is_monochrome(text: &str) -> bool {
    if !(text.contains("currentColor") || text.contains("ColorScheme-")) {
        return false;
    }
    let mut body = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("<style") {
        body.push_str(&rest[..start]);
        match rest[start..].find("</style>") {
            Some(end) => rest = &rest[start + end + "</style>".len()..],
            None => {
                rest = "";
                break;
            }
        }
    }
    body.push_str(rest);
    let lower = body.to_ascii_lowercase();
    !(lower.contains("fill=\"#")
        || lower.contains("fill='#")
        || lower.contains("fill:#")
        || lower.contains("stroke=\"#")
        || lower.contains("stroke='#")
        || lower.contains("stroke:#")
        || lower.contains("stop-color")
        || lower.contains("url(#"))
}

/// Theme SVGs are often stored at 16–64 px. GPUI rasterizes `img()` from that declared
/// size, so a 16 px app icon stretched onto a 48 px well looks blocky. Rewrite the SVG
/// onto a larger canvas and keep the original viewBox so the raster stays sharp.
pub fn prepare_icon(path: &Path) -> PathBuf {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    if !ext.eq_ignore_ascii_case("svg") {
        return path.to_path_buf();
    }
    let Ok(meta) = fs::metadata(path) else { return path.to_path_buf() };
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let key = format!("{:x}", md5::compute(format!("{}:{mtime}:{ICON_CANVAS}:v2", path.display()).as_bytes()));
    let dir = cache_dir().join("icons");
    let out = dir.join(format!("{key}.svg"));
    if out.is_file() {
        return out;
    }
    let Ok(text) = fs::read_to_string(path) else { return path.to_path_buf() };
    let Some(rewritten) = rewrite_svg_canvas(&text, ICON_CANVAS) else { return path.to_path_buf() };
    if fs::create_dir_all(&dir).is_err() || fs::write(&out, rewritten).is_err() {
        return path.to_path_buf();
    }
    out
}

/// GPUI's SVG painter drops or warps many Fluent paths, so toolbar icons come out as
/// broken shapes. Rasterize with resvg and show the PNG instead.
pub fn display_icon(path: &Path, px: u32, tint: Option<u32>) -> PathBuf {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    if !ext.eq_ignore_ascii_case("svg") {
        return path.to_path_buf();
    }
    let px = px.max(16);
    let Ok(meta) = fs::metadata(path) else { return path.to_path_buf() };
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let tint_key = tint.map(|c| format!("{c:06x}")).unwrap_or_else(|| "raw".into());
    let key = format!("{:x}", md5::compute(format!("{}:{mtime}:{px}:{tint_key}:png1", path.display()).as_bytes()));
    let dir = cache_dir().join("icons");
    let out = dir.join(format!("{key}.png"));
    if out.is_file() {
        return out;
    }
    let Some(png) = raster_svg(path, px, tint) else { return path.to_path_buf() };
    if fs::create_dir_all(&dir).is_err() || fs::write(&out, png).is_err() {
        return path.to_path_buf();
    }
    out
}

fn raster_svg(path: &Path, px: u32, tint: Option<u32>) -> Option<Vec<u8>> {
    let data = fs::read(path).ok()?;
    let opt = resvg::usvg::Options::default();
    let tree = resvg::usvg::Tree::from_data(&data, &opt, &resvg::usvg::Resolvers::default()).ok()?;
    let src = tree.size();
    let mut pixmap = resvg::tiny_skia::Pixmap::new(px, px)?;
    let scale = (px as f32 / src.width()).min(px as f32 / src.height());
    let dx = (px as f32 - src.width() * scale) * 0.5;
    let dy = (px as f32 - src.height() * scale) * 0.5;
    let transform = resvg::tiny_skia::Transform::from_row(scale, 0.0, 0.0, scale, dx, dy);
    resvg::render(&tree, transform, &mut pixmap.as_mut());
    if let Some(color) = tint {
        tint_pixmap(&mut pixmap, color);
    }
    pixmap.encode_png().ok()
}

fn tint_pixmap(pixmap: &mut resvg::tiny_skia::Pixmap, color: u32) {
    let r = ((color >> 16) & 0xff) as u16;
    let g = ((color >> 8) & 0xff) as u16;
    let b = (color & 0xff) as u16;
    for px in pixmap.pixels_mut() {
        let a = px.alpha();
        if a == 0 {
            continue;
        }
        let nr = (r * a as u16 / 255) as u8;
        let ng = (g * a as u16 / 255) as u8;
        let nb = (b * a as u16 / 255) as u8;
        if let Some(next) = resvg::tiny_skia::PremultipliedColorU8::from_rgba(nr, ng, nb, a) {
            *px = next;
        }
    }
}

fn rewrite_svg_canvas(svg: &str, px: u32) -> Option<String> {
    let start = svg.find("<svg").or_else(|| svg.find("<SVG"))?;
    let end = svg[start..].find('>')? + start;
    let tag = &svg[start..=end];
    let had_viewbox = svg_attr_value(tag, "viewBox").or_else(|| svg_attr_value(tag, "viewbox")).is_some();
    let orig_w = svg_attr_value(tag, "width").and_then(|v| parse_svg_len(&v));
    let orig_h = svg_attr_value(tag, "height").and_then(|v| parse_svg_len(&v));
    let mut cleaned = strip_svg_attr(tag, "width");
    cleaned = strip_svg_attr(&cleaned, "height");
    let insert_at = if cleaned.ends_with("/>") { cleaned.len() - 2 } else { cleaned.len() - 1 };
    // Icons such as Breeze `computer.svg` declare a 64 px canvas and no viewBox.
    // Stretching width/height alone leaves the artwork in the corner, so the icon
    // then looks tiny once the whole canvas is fitted into the UI slot.
    let viewbox = if had_viewbox {
        String::new()
    } else if let (Some(w), Some(h)) = (orig_w, orig_h) {
        format!(" viewBox=\"0 0 {w} {h}\"")
    } else if let Some(w) = orig_w.or(orig_h) {
        format!(" viewBox=\"0 0 {w} {w}\"")
    } else {
        String::new()
    };
    cleaned.insert_str(insert_at, &format!("{viewbox} width=\"{px}\" height=\"{px}\""));
    Some(format!("{}{}{}", &svg[..start], cleaned, &svg[end + 1..]))
}

fn svg_attr_value(tag: &str, name: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    let needle = name.to_ascii_lowercase();
    let mut i = 0;
    while i < tag.len() {
        if lower[i..].starts_with(&needle) {
            let prev_ok = i == 0 || {
                let c = tag.as_bytes()[i - 1];
                !c.is_ascii_alphanumeric() && c != b'-' && c != b':'
            };
            let after = i + needle.len();
            if prev_ok {
                let rest = tag[after..].trim_start();
                if rest.starts_with('=') {
                    let mut j = after;
                    while j < tag.len() && tag.as_bytes()[j].is_ascii_whitespace() {
                        j += 1;
                    }
                    if j < tag.len() && tag.as_bytes()[j] == b'=' {
                        j += 1;
                        while j < tag.len() && tag.as_bytes()[j].is_ascii_whitespace() {
                            j += 1;
                        }
                        if j < tag.len() && (tag.as_bytes()[j] == b'"' || tag.as_bytes()[j] == b'\'') {
                            let q = tag.as_bytes()[j];
                            j += 1;
                            let start = j;
                            while j < tag.len() && tag.as_bytes()[j] != q {
                                j += 1;
                            }
                            return Some(tag[start..j].to_string());
                        }
                    }
                }
            }
        }
        let ch = tag[i..].chars().next().unwrap();
        i += ch.len_utf8();
    }
    None
}

fn parse_svg_len(raw: &str) -> Option<f32> {
    let s = raw.trim().trim_end_matches("px").trim();
    s.parse::<f32>().ok().filter(|v| *v > 0.0)
}

fn strip_svg_attr(tag: &str, name: &str) -> String {
    let lower = tag.to_ascii_lowercase();
    let mut out = String::with_capacity(tag.len());
    let mut i = 0;
    while i < tag.len() {
        if lower[i..].starts_with(name) {
            let prev_ok = i == 0 || {
                let c = tag.as_bytes()[i - 1];
                !c.is_ascii_alphanumeric() && c != b'-' && c != b':'
            };
            let after = i + name.len();
            let rest = tag[after..].trim_start();
            if prev_ok && rest.starts_with('=') {
                let mut j = after;
                while j < tag.len() && tag.as_bytes()[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j < tag.len() && tag.as_bytes()[j] == b'=' {
                    j += 1;
                    while j < tag.len() && tag.as_bytes()[j].is_ascii_whitespace() {
                        j += 1;
                    }
                    if j < tag.len() && (tag.as_bytes()[j] == b'"' || tag.as_bytes()[j] == b'\'') {
                        let q = tag.as_bytes()[j];
                        j += 1;
                        while j < tag.len() && tag.as_bytes()[j] != q {
                            j += 1;
                        }
                        if j < tag.len() {
                            j += 1;
                        }
                    } else {
                        while j < tag.len() && !tag.as_bytes()[j].is_ascii_whitespace() && tag.as_bytes()[j] != b'>' && tag.as_bytes()[j] != b'/' {
                            j += 1;
                        }
                    }
                    i = j;
                    continue;
                }
            }
        }
        let ch = tag[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn resolve_icon(path: &Path, is_dir: bool) -> Option<Arc<Path>> {
    if is_dir {
        if let Some(icon) = custom_folder_icon(path) {
            return Some(icon);
        }
        let mut names: Vec<String> = Vec::new();
        names.extend(folder_icon_name(path).map(String::from));
        names.push("folder".into());
        return lookup_icon(&names);
    }
    let key = file_icon_key(path);
    static FILE_ICONS: LazyLock<Mutex<HashMap<String, Option<Arc<Path>>>>> = LazyLock::new(Default::default);
    if let Some(hit) = FILE_ICONS.lock().ok().and_then(|c| c.get(&key).cloned()) {
        return hit;
    }
    let mut names: Vec<String> = Vec::new();
    if let Some(m) = mime_guess::from_path(path).first() {
        names.push(format!("{}-{}", m.type_(), m.subtype()));
        names.push(format!("{}-x-generic", m.type_()));
    }
    names.extend(["text-x-generic".to_string(), "unknown".to_string()]);
    let found = lookup_icon(&names);
    if let Ok(mut cache) = FILE_ICONS.lock() {
        cache.insert(key, found.clone());
    }
    found
}

/// Files that share a suffix share an icon. Compound archive names stay distinct from a bare `.gz`.
fn file_icon_key(path: &Path) -> String {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("").to_ascii_lowercase();
    for compound in [".tar.gz", ".tar.bz2", ".tar.xz", ".tar.zst", ".tar.lz", ".tar.lzma"] {
        if name.ends_with(compound) {
            return compound.to_string();
        }
    }
    match path.extension().and_then(|e| e.to_str()) {
        Some(ext) if !ext.is_empty() => ext.to_ascii_lowercase(),
        _ => format!("name:{name}"),
    }
}

/// Dolphin and KDE store a folder's icon in `.directory`. A theme name or an image path both work.
pub fn custom_folder_icon(path: &Path) -> Option<Arc<Path>> {
    let spec = folder_icon_spec(path)?;
    let candidate = PathBuf::from(&spec);
    let file = if candidate.is_absolute() {
        candidate
    } else {
        path.join(&candidate)
    };
    if file.is_file() {
        return Some(Arc::from(prepare_icon(&file).as_path()));
    }
    lookup_icon(&[spec, "folder".into()])
}

fn folder_icon_spec(path: &Path) -> Option<String> {
    let desktop = path.join(".directory");
    if let Ok(text) = fs::read_to_string(&desktop) {
        for line in text.lines() {
            if let Some(value) = line.strip_prefix("Icon=") {
                let value = value.trim();
                if !value.is_empty() {
                    return Some(value.to_string());
                }
            }
        }
    }
    match xattr::get(path, "metadata::custom-icon") {
        Ok(Some(v)) => {
            let value = String::from_utf8_lossy(&v).trim().trim_start_matches("file://").to_string();
            (!value.is_empty()).then_some(value)
        }
        _ => None,
    }
}

pub fn set_folder_icon(path: &Path, icon: &Path) -> Result<(), String> {
    if !path.is_dir() {
        return Err("Only folders can have a custom icon.".into());
    }
    if !icon.is_file() {
        return Err("Choose an image file for the icon.".into());
    }
    let desktop = path.join(".directory");
    let mut lines = fs::read_to_string(&desktop).unwrap_or_else(|_| "[Desktop Entry]\n".into()).lines().map(str::to_string).collect::<Vec<_>>();
    if !lines.iter().any(|l| l.trim() == "[Desktop Entry]") {
        lines.insert(0, "[Desktop Entry]".into());
    }
    let icon_line = format!("Icon={}", icon.display());
    if let Some(existing) = lines.iter_mut().find(|l| l.starts_with("Icon=")) {
        *existing = icon_line;
    } else {
        lines.push(icon_line);
    }
    fs::write(&desktop, lines.join("\n") + "\n").map_err(|e| format!("Couldn't save the folder icon: {e}"))?;
    let _ = xattr::set(path, "metadata::custom-icon", icon.display().to_string().as_bytes());
    Ok(())
}

pub fn clear_folder_icon(path: &Path) -> Result<(), String> {
    let desktop = path.join(".directory");
    if let Ok(text) = fs::read_to_string(&desktop) {
        let kept: Vec<&str> = text.lines().filter(|l| !l.starts_with("Icon=")).collect();
        let only_header = kept.iter().all(|l| l.trim().is_empty() || l.trim() == "[Desktop Entry]");
        if only_header {
            let _ = fs::remove_file(&desktop);
        } else {
            fs::write(&desktop, kept.join("\n") + "\n").map_err(|e| format!("Couldn't reset the folder icon: {e}"))?;
        }
    }
    let _ = xattr::remove(path, "metadata::custom-icon");
    Ok(())
}

pub fn choose_icon_file() -> Option<PathBuf> {
    let output = if which("kdialog").is_some() {
        Command::new("kdialog").args(["--getopenfilename", ".", "Images (*.png *.svg *.jpg *.jpeg *.webp)"]).output()
    } else if which("zenity").is_some() {
        Command::new("zenity").args(["--file-selection", "--title=Choose a folder icon", "--file-filter=Images | *.png *.svg *.jpg *.jpeg *.webp"]).output()
    } else {
        return None;
    };
    let out = output.ok()?;
    if !out.status.success() {
        return None;
    }
    let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!path.is_empty()).then(|| PathBuf::from(path))
}

/// Immediate children of `dir`, largest first. Folder sizes include everything inside them.
pub fn folder_usage(dir: &Path) -> Vec<(String, u64)> {
    let Ok(entries) = fs::read_dir(dir) else { return Vec::new() };
    let mut rows = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        let size = if path.is_dir() { total_size(std::slice::from_ref(&path)).0 } else { fs::symlink_metadata(&path).map(|m| m.len()).unwrap_or(0) };
        rows.push((name, size));
    }
    rows.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.to_lowercase().cmp(&b.0.to_lowercase())));
    rows
}

/// Icon for the well-known user folders (works with localized and relocated XDG directories).
pub fn folder_icon_name(path: &Path) -> Option<&'static str> {
    if path == home_dir() {
        return Some("user-home");
    }
    user_dirs().iter().find(|(_, p)| p == path).map(|(k, _)| match k.as_str() {
        "DESKTOP" => "user-desktop",
        "DOCUMENTS" => "folder-documents",
        "DOWNLOAD" => "folder-download",
        "MUSIC" => "folder-music",
        "PICTURES" => "folder-pictures",
        _ => "folder-videos",
    })
}

/// (KEY, path) for Desktop, Documents, Download, Pictures, Music, Videos.
/// Read from `~/.config/user-dirs.dirs`, falling back to the English names.
pub fn user_dirs() -> &'static Vec<(String, PathBuf)> {
    static DIRS: OnceLock<Vec<(String, PathBuf)>> = OnceLock::new();
    DIRS.get_or_init(|| {
        let home = home_dir();
        let cfg = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|| home.join(".config"));
        let raw = fs::read_to_string(cfg.join("user-dirs.dirs")).unwrap_or_default();
        parse_user_dirs(&raw, &home)
    })
}

pub fn parse_user_dirs(raw: &str, home: &Path) -> Vec<(String, PathBuf)> {
    let wanted = [
        ("DESKTOP", "Desktop"),
        ("DOCUMENTS", "Documents"),
        ("DOWNLOAD", "Downloads"),
        ("PICTURES", "Pictures"),
        ("MUSIC", "Music"),
        ("VIDEOS", "Videos"),
    ];
    wanted
        .iter()
        .map(|(key, english)| {
            let found = raw.lines().find_map(|l| {
                let l = l.trim();
                let rest = l.strip_prefix(&format!("XDG_{key}_DIR="))?;
                let v = rest.trim().trim_matches('"').replace("$HOME", &home.to_string_lossy());
                Some(PathBuf::from(v))
            });
            (key.to_string(), found.unwrap_or_else(|| home.join(english)))
        })
        .collect()
}

pub fn thumb_kind(path: &Path) -> Option<ThumbKind> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "png" | "jpg" | "jpeg" | "jpe" | "gif" | "webp" | "bmp" | "tif" | "tiff" | "ico" => Some(ThumbKind::Image),
        "mp4" | "mkv" | "webm" | "avi" | "mov" | "wmv" | "flv" | "m4v" | "mpg" | "mpeg" | "ogv" | "3gp" => {
            Some(ThumbKind::Video)
        }
        "pdf" => Some(ThumbKind::Pdf),
        "appimage" => Some(ThumbKind::AppImage),
        _ => None,
    }
}

pub fn is_appimage(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("appimage"))
}

fn file_uri(path: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    let mut uri = String::from("file://");
    for &b in path.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~/".contains(&b) {
            uri.push(b as char);
        } else {
            uri.push_str(&format!("%{b:02X}"));
        }
    }
    uri
}

fn thumb_cache_path(path: &Path, size_dir: &str) -> PathBuf {
    let cache = std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from).unwrap_or_else(|| home_dir().join(".cache"));
    cache.join("thumbnails").join(size_dir).join(format!("{:x}.png", md5::compute(file_uri(path).as_bytes())))
}

/// An existing, up-to-date thumbnail from the shared freedesktop cache (also filled by Dolphin).
pub fn cached_thumbnail(path: &Path, modified: Option<SystemTime>) -> Option<Arc<Path>> {
    let video = thumb_kind(path) == Some(ThumbKind::Video);
    for dir in ["large", "normal"] {
        let p = thumb_cache_path(path, dir);
        if let Ok(m) = fs::metadata(&p) {
            let fresh = match (m.modified().ok(), modified) {
                (Some(t), Some(src)) => t >= src,
                _ => true,
            };
            if fresh && (!video || video_thumb_has_film_strip(&p)) {
                return Some(Arc::from(p.as_path()));
            }
        }
    }
    None
}

/// True when the large cache already has a film-strip video thumbnail.
pub fn video_large_thumb_ready(path: &Path, modified: Option<SystemTime>) -> bool {
    let p = thumb_cache_path(path, "large");
    let Ok(m) = fs::metadata(&p) else { return false };
    let fresh = match (m.modified().ok(), modified) {
        (Some(t), Some(src)) => t >= src,
        _ => true,
    };
    fresh && video_thumb_has_film_strip(&p)
}

fn luma(px: &image::Rgba<u8>) -> u8 {
    ((px[0] as u16 * 3 + px[1] as u16 * 6 + px[2] as u16) / 10) as u8
}

/// Dolphin/KDE video thumbnails have light sprocket holes on dark strips at both sides.
fn image_has_film_strip(img: &image::RgbaImage) -> bool {
    let (w, h) = img.dimensions();
    if w < 32 || h < 16 {
        return false;
    }
    let band = (w / 12).clamp(4, 16);
    let side_ok = |left: bool| {
        let xs: Vec<u32> = if left { (1..band).collect() } else { (w - band..w - 1).collect() };
        let mut bright = 0u32;
        let mut dark_edge = 0u32;
        let edge_x = if left { 0 } else { w - 1 };
        for y in 0..h {
            if luma(img.get_pixel(edge_x, y)) < 40 {
                dark_edge += 1;
            }
            if xs.iter().any(|&x| luma(img.get_pixel(x, y)) > 160) {
                bright += 1;
            }
        }
        dark_edge * 2 >= h && bright >= (h / 10).max(3)
    };
    side_ok(true) && side_ok(false)
}

fn video_thumb_has_film_strip(path: &Path) -> bool {
    image::open(path).ok().map(|img| image_has_film_strip(&img.to_rgba8())).unwrap_or(false)
}

/// Draws the film-strip edges Dolphin puts on video thumbnails.
fn decorate_video_thumb(img: &mut image::RgbaImage) {
    let (w, h) = img.dimensions();
    if w < 24 || h < 16 {
        return;
    }
    let strip = (w / 12).clamp(6, 18);
    let hole_w = (strip / 2).max(2);
    let hole_h = (h / 16).clamp(3, 8);
    let gap = hole_h + (h / 20).max(2);
    let strip_color = image::Rgba([16, 16, 16, 255]);
    let hole_color = image::Rgba([232, 232, 232, 255]);
    for y in 0..h {
        for x in 0..strip {
            img.put_pixel(x, y, strip_color);
            img.put_pixel(w - 1 - x, y, strip_color);
        }
    }
    let mut y = gap / 2;
    while y + hole_h < h {
        let left = (strip - hole_w) / 2;
        let right = w - strip + (strip - hole_w) / 2;
        for dy in 0..hole_h {
            for dx in 0..hole_w {
                img.put_pixel(left + dx, y + dy, hole_color);
                img.put_pixel(right + dx, y + dy, hole_color);
            }
        }
        y += gap;
    }
}

fn write_thumb_png(img: &image::RgbaImage, out: &Path, uri: &str, mtime: u64) -> Option<()> {
    let file = fs::File::create(out).ok()?;
    let mut enc = png::Encoder::new(io::BufWriter::new(file), img.width(), img.height());
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.add_text_chunk("Thumb::URI".to_string(), uri.to_string()).ok()?;
    enc.add_text_chunk("Thumb::MTime".to_string(), mtime.to_string()).ok()?;
    let mut w = enc.write_header().ok()?;
    w.write_image_data(img.as_raw()).ok()?;
    w.finish().ok()?;
    let _ = fs::set_permissions(out, fs::Permissions::from_mode(0o600));
    Some(())
}

fn grab_video_frame(path: &Path, raw: &Path, seek: &str) -> bool {
    let _ = fs::remove_file(raw);
    Command::new("ffmpeg")
        .args(["-y", "-v", "error", "-ss", seek, "-i"])
        .arg(path)
        .args(["-frames:v", "1", "-vf", "scale=256:-2"])
        .arg(raw)
        .output()
        .map(|o| o.status.success() && raw.is_file())
        .unwrap_or(false)
}

fn load_for_thumbnail(path: &Path, kind: ThumbKind, tmp: &Path) -> Option<image::DynamicImage> {
    match kind {
        ThumbKind::Image => {
            let reader = image::ImageReader::open(path).ok()?.with_guessed_format().ok()?;
            let mut decoder = image::ImageReader::into_decoder(reader).ok()?;
            let orientation = image::ImageDecoder::orientation(&mut decoder).ok();
            let mut img = image::DynamicImage::from_decoder(decoder).ok()?;
            if let Some(o) = orientation {
                img.apply_orientation(o);
            }
            Some(img)
        }
        ThumbKind::Video => {
            let raw = tmp.with_extension("raw.png");
            let img = if which("ffmpegthumbnailer").is_some() {
                let ok = Command::new("ffmpegthumbnailer")
                    .args(["-s", "256", "-c", "png", "-i"])
                    .arg(path)
                    .arg("-o")
                    .arg(&raw)
                    .output()
                    .map(|o| o.status.success())
                    .unwrap_or(false);
                if ok { image::open(&raw).ok() } else { None }
            } else if which("ffmpeg").is_some() {
                let from_seek = grab_video_frame(path, &raw, "3").then(|| image::open(&raw).ok()).flatten();
                from_seek.or_else(|| grab_video_frame(path, &raw, "0").then(|| image::open(&raw).ok()).flatten())
            } else {
                None
            };
            let _ = fs::remove_file(&raw);
            img
        }
        ThumbKind::Pdf => {
            if which("pdftoppm").is_none() {
                return None;
            }
            let prefix = tmp.with_extension("pdfraw");
            let ok = Command::new("pdftoppm")
                .args(["-png", "-f", "1", "-l", "1", "-singlefile", "-scale-to", "256"])
                .arg(path)
                .arg(&prefix)
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false);
            let raw = prefix.with_extension("pdfraw.png");
            let img = if ok { image::open(&raw).ok() } else { None };
            let _ = fs::remove_file(&raw);
            img
        }
        ThumbKind::Folder => None,
        ThumbKind::AppImage => load_appimage_icon(path, tmp),
    }
}

/// Type-2 AppImages are ELF files with the squashfs image appended. The payload
/// starts right after the section header table. Never execute the file to read it.
fn appimage_squashfs_offset(path: &Path) -> Option<u64> {
    let mut file = fs::File::open(path).ok()?;
    let mut hdr = [0u8; 64];
    file.read_exact(&mut hdr).ok()?;
    if &hdr[..4] != b"\x7fELF" || &hdr[8..11] != b"AI\x02" {
        return None;
    }
    let le = hdr[5] == 1;
    let u16_at = |i: usize| {
        let b = [hdr[i], hdr[i + 1]];
        if le { u16::from_le_bytes(b) } else { u16::from_be_bytes(b) }
    };
    let (shoff, shentsize, shnum) = if hdr[4] == 2 {
        let mut b = [0u8; 8];
        b.copy_from_slice(&hdr[40..48]);
        let shoff = if le { u64::from_le_bytes(b) } else { u64::from_be_bytes(b) };
        (shoff, u16_at(58) as u64, u16_at(60) as u64)
    } else if hdr[4] == 1 {
        let mut b = [0u8; 4];
        b.copy_from_slice(&hdr[32..36]);
        let shoff = if le { u32::from_le_bytes(b) } else { u32::from_be_bytes(b) } as u64;
        (shoff, u16_at(46) as u64, u16_at(48) as u64)
    } else {
        return None;
    };
    if shoff == 0 || shentsize == 0 || shnum == 0 {
        return None;
    }
    let offset = shoff.checked_add(shentsize.checked_mul(shnum)?)?;
    use std::io::{Seek, SeekFrom};
    file.seek(SeekFrom::Start(offset)).ok()?;
    let mut magic = [0u8; 4];
    file.read_exact(&mut magic).ok()?;
    matches!(&magic, b"hsqs" | b"sqsh" | b"shsq" | b"qshs").then_some(offset)
}

fn safe_archive_member(name: &Path) -> Option<PathBuf> {
    if name.as_os_str().is_empty() || name.is_absolute() {
        return None;
    }
    if name.components().any(|c| !matches!(c, std::path::Component::Normal(_))) {
        return None;
    }
    Some(name.to_path_buf())
}

fn extract_appimage_members(app: &Path, offset: u64, work: &Path, members: &[PathBuf]) -> bool {
    if members.is_empty() {
        return false;
    }
    if which("unsquashfs").is_some() {
        let mut cmd = Command::new("unsquashfs");
        cmd.args(["-q", "-f", "-no-xattrs", "-o", &offset.to_string(), "-d"]).arg(work).arg(app);
        for member in members {
            cmd.arg(member);
        }
        return cmd.output().map(|o| o.status.success()).unwrap_or(false);
    }
    // 7z reads the embedded squashfs and does not run the AppImage.
    if which("7z").is_some() || which("7za").is_some() {
        let bin = if which("7z").is_some() { "7z" } else { "7za" };
        let mut cmd = Command::new(bin);
        cmd.args(["x", "-y", "-bd", &format!("-o{}", work.display())]).arg(app);
        for member in members {
            cmd.arg(member);
        }
        return cmd.output().map(|o| o.status.success()).unwrap_or(false);
    }
    false
}

fn appimage_root_icons(app: &Path) -> Vec<PathBuf> {
    let bin = if which("7z").is_some() {
        "7z"
    } else if which("7za").is_some() {
        "7za"
    } else {
        return Vec::new();
    };
    let Ok(out) = Command::new(bin).args(["l", "-ba", "-slt"]).arg(app).output() else { return Vec::new() };
    if !out.status.success() {
        return Vec::new();
    }
    let mut names = Vec::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let Some(name) = line.strip_prefix("Path = ") else { continue };
        let path = Path::new(name);
        if path.components().count() != 1 {
            continue;
        }
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
        if (ext == "png" || ext == "svg") && safe_archive_member(path).is_some() {
            names.push(path.to_path_buf());
        }
    }
    names
}

fn load_appimage_icon(path: &Path, tmp: &Path) -> Option<image::DynamicImage> {
    if !is_appimage(path) {
        return None;
    }
    let offset = appimage_squashfs_offset(path)?;
    let work = tmp.with_extension("appimg");
    let _ = fs::remove_dir_all(&work);
    fs::create_dir_all(&work).ok()?;
    let mut members = vec![PathBuf::from(".DirIcon")];
    members.extend(appimage_root_icons(path));
    let _ = extract_appimage_members(path, offset, &work, &members);
    let diricon = work.join(".DirIcon");
    if let Ok(target) = fs::read_link(&diricon) {
        if let Some(member) = safe_archive_member(&target) {
            let _ = extract_appimage_members(path, offset, &work, &[member]);
        }
    }
    let mut candidates = Vec::new();
    if diricon.exists() {
        candidates.push(diricon.clone());
    }
    if let Ok(rd) = fs::read_dir(&work) {
        for item in rd.flatten() {
            let p = item.path();
            let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
            if ext == "png" || ext == "svg" {
                candidates.push(p);
            }
        }
    }
    let img = candidates.into_iter().find_map(|p| open_icon_image(&p, tmp));
    let _ = fs::remove_dir_all(&work);
    img
}

fn open_icon_image(path: &Path, tmp: &Path) -> Option<image::DynamicImage> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    if ext == "svg" {
        if which("rsvg-convert").is_none() {
            return None;
        }
        let raw = tmp.with_extension("svg.png");
        let ok = Command::new("rsvg-convert")
            .args(["-w", "256", "-h", "256", "-o"])
            .arg(&raw)
            .arg(path)
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        let img = if ok { image::open(&raw).ok() } else { None };
        let _ = fs::remove_file(&raw);
        return img;
    }
    image::open(path).ok()
}

fn folder_preview_cache_path(dir: &Path) -> PathBuf {
    cache_dir()
        .join("folder-previews")
        .join(format!("{:x}.png", md5::compute(format!("v5:{}", dir.display()).as_bytes())))
}

fn folder_preview_slot_path(dir: &Path, slot: usize) -> PathBuf {
    let base = folder_preview_cache_path(dir);
    if slot == 0 {
        base
    } else {
        base.with_file_name(format!(
            "{}-{slot}.png",
            base.file_stem().and_then(|s| s.to_str()).unwrap_or("preview")
        ))
    }
}

fn preview_fresh(path: &Path, modified: Option<SystemTime>) -> bool {
    let Ok(m) = fs::metadata(path) else { return false };
    match (m.modified().ok(), modified) {
        (Some(t), Some(src)) => t >= src,
        _ => true,
    }
}

/// Drops cached folder faces so the next listing rebuilds them from current media.
pub fn invalidate_folder_previews(dir: &Path) {
    for slot in 0..4 {
        let _ = fs::remove_file(folder_preview_slot_path(dir, slot));
    }
}

/// Cached folder previews, first picture first. Empty when the folder has no fresh preview.
pub fn cached_folder_previews(dir: &Path, modified: Option<SystemTime>) -> Vec<Arc<Path>> {
    let mut out = Vec::new();
    for slot in 0..4 {
        let p = folder_preview_slot_path(dir, slot);
        if preview_fresh(&p, modified) {
            out.push(Arc::from(p.as_path()));
        } else if slot == 0 {
            break;
        }
    }
    out
}

/// Media files inside `dir`, including nested folders, images first. Caps keep huge trees cheap.
pub fn folder_preview_media(dir: &Path) -> Vec<PathBuf> {
    let mut images = Vec::new();
    let mut videos = Vec::new();
    let mut budget = 600usize;
    collect_preview_media(dir, 0, &mut budget, &mut images, &mut videos);
    images.into_iter().chain(videos).take(4).collect()
}

fn collect_preview_media(dir: &Path, depth: u8, budget: &mut usize, images: &mut Vec<PathBuf>, videos: &mut Vec<PathBuf>) {
    if depth > 3 || *budget == 0 || images.len() >= 4 {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else { return };
    let mut children = Vec::new();
    for item in rd.flatten() {
        if *budget == 0 || images.len() >= 4 {
            break;
        }
        *budget -= 1;
        let name = item.file_name();
        if name.to_string_lossy().starts_with('.') {
            continue;
        }
        let path = item.path();
        if path.is_dir() {
            children.push(path);
            continue;
        }
        if !path.is_file() {
            continue;
        }
        match thumb_kind(&path) {
            Some(ThumbKind::Image) => images.push(path),
            Some(ThumbKind::Video) if videos.len() < 4 => videos.push(path),
            _ => {}
        }
    }
    if images.len() >= 4 {
        return;
    }
    for child in children {
        collect_preview_media(&child, depth + 1, budget, images, videos);
        if images.len() >= 4 || (images.is_empty() && videos.len() >= 4) {
            break;
        }
    }
}

fn save_folder_preview_slot(src: &Path, dest: &Path) -> Option<()> {
    let img = image::open(src).ok()?;
    let canvas = img.resize_to_fill(192, 144, image::imageops::FilterType::Triangle).to_rgba8();
    let parent = dest.parent()?;
    fs::create_dir_all(parent).ok()?;
    let tmp = dest.with_file_name(format!(
        "{}.tmp{}.png",
        dest.file_stem().and_then(|s| s.to_str()).unwrap_or("preview"),
        std::process::id()
    ));
    canvas.save(&tmp).ok()?;
    fs::rename(&tmp, dest).ok()?;
    Some(())
}

/// Builds up to four media previews for `dir` and returns the first cached PNG.
pub fn make_folder_preview(dir: &Path) -> Option<PathBuf> {
    let meta = fs::metadata(dir).ok()?;
    if !meta.is_dir() {
        return None;
    }
    let modified = meta.modified().ok();
    let cached = cached_folder_previews(dir, modified);
    if !cached.is_empty() {
        return Some(cached[0].to_path_buf());
    }
    let media = folder_preview_media(dir);
    if media.is_empty() {
        return None;
    }
    let mut saved = 0usize;
    for (slot, path) in media.into_iter().take(4).enumerate() {
        let thumb = make_thumbnail(&path).or_else(|| {
            (thumb_kind(&path) == Some(ThumbKind::Image)).then_some(path)
        });
        let Some(thumb) = thumb else { continue };
        if save_folder_preview_slot(&thumb, &folder_preview_slot_path(dir, slot)).is_some() {
            saved += 1;
        }
    }
    (saved > 0).then(|| folder_preview_cache_path(dir))
}

/// Generates (or reuses) a 256px thumbnail in the shared cache and returns its path.
pub fn make_thumbnail(path: &Path) -> Option<PathBuf> {
    if path.is_dir() {
        return make_folder_preview(path);
    }
    let kind = thumb_kind(path)?;
    let meta = fs::metadata(path).ok()?;
    let modified = meta.modified().ok();
    let out = thumb_cache_path(path, "large");
    if let (Ok(m), Some(src)) = (fs::metadata(&out), modified) {
        if m.modified().ok().is_some_and(|t| t >= src) && (kind != ThumbKind::Video || video_thumb_has_film_strip(&out)) {
            return Some(out);
        }
    }
    let dir = out.parent()?;
    if !dir.exists() {
        fs::create_dir_all(dir).ok()?;
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    }
    let tmp = out.with_extension(format!("tmp{}", std::process::id()));
    let img = load_for_thumbnail(path, kind, &tmp)?;
    let mut thumb = img.thumbnail(256, 256).to_rgba8();
    if kind == ThumbKind::Video && !image_has_film_strip(&thumb) {
        decorate_video_thumb(&mut thumb);
    }
    let mtime = modified.and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok()).map(|d| d.as_secs()).unwrap_or(0);
    let ok = write_thumb_png(&thumb, &tmp, &file_uri(path), mtime).is_some() && fs::rename(&tmp, &out).is_ok();
    if !ok {
        let _ = fs::remove_file(&tmp);
        return None;
    }
    Some(out)
}

/// Runs a handful of thumbnail jobs in parallel (used from a background task).
pub fn thumbnail_batch(paths: Vec<PathBuf>) -> Vec<(PathBuf, Option<PathBuf>)> {
    std::thread::scope(|s| {
        let handles: Vec<_> =
            paths.into_iter().map(|p| s.spawn(move || { let r = make_thumbnail(&p); (p, r) })).collect();
        handles.into_iter().filter_map(|h| h.join().ok()).collect()
    })
}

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
// Drives (/proc/mounts + statvfs + /dev/disk/by-label)
// ----------------------------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct Drive {
    pub name: SharedString,
    /// Mount point (empty for devices that are not mounted yet).
    pub path: PathBuf,
    pub total: u64,
    pub free: u64,
    pub device: Option<String>,
    /// Parent disk (e.g. /dev/sdb for /dev/sdb1) used for "safely remove".
    pub parent: Option<String>,
    pub mounted: bool,
    pub removable: bool,
    pub remote: bool,
}

/// One row of `lsblk -P` output.
#[derive(Clone, Debug, Default)]
pub struct BlockDev {
    pub path: String,
    pub label: String,
    pub fstype: String,
    pub size: u64,
    pub mountpoint: String,
    pub rm: bool,
    pub hotplug: bool,
    pub kind: String,
    pub model: String,
    pub pkname: String,
}

fn unescape_lsblk(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' && i + 3 < b.len() + 0 && b[i + 1] == b'x' {
            if let Ok(v) = u8::from_str_radix(&s[i + 2..i + 4], 16) {
                out.push(v);
                i += 4;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Parses `lsblk -P` (KEY="value" pairs, values with \xNN escapes).
pub fn parse_lsblk(text: &str) -> Vec<BlockDev> {
    let mut out = Vec::new();
    for line in text.lines() {
        let mut map: HashMap<&str, String> = HashMap::new();
        let mut rest = line.trim();
        while let Some(eq) = rest.find("=\"") {
            let key = rest[..eq].trim();
            let after = &rest[eq + 2..];
            let Some(end) = after.find('"') else { break };
            map.insert(key, unescape_lsblk(&after[..end]));
            rest = after[end + 1..].trim_start();
        }
        if map.is_empty() {
            continue;
        }
        let get = |k: &str| map.get(k).cloned().unwrap_or_default();
        out.push(BlockDev {
            path: get("PATH"),
            label: get("LABEL"),
            fstype: get("FSTYPE"),
            size: get("SIZE").parse().unwrap_or(0),
            mountpoint: get("MOUNTPOINT"),
            rm: get("RM") == "1",
            hotplug: get("HOTPLUG") == "1",
            kind: get("TYPE"),
            model: get("MODEL").trim().to_string(),
            pkname: get("PKNAME"),
        });
    }
    out
}

pub fn lsblk() -> Vec<BlockDev> {
    // Debug aid: KFILES_LSBLK_FILE=<captured `lsblk -P` output> pretends those devices exist.
    if let Some(f) = std::env::var_os("KFILES_LSBLK_FILE") {
        return parse_lsblk(&fs::read_to_string(f).unwrap_or_default());
    }
    Command::new("lsblk")
        .args(["-P", "-b", "-o", "NAME,PATH,LABEL,FSTYPE,SIZE,MOUNTPOINT,RM,HOTPLUG,TYPE,MODEL,PKNAME"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| parse_lsblk(&String::from_utf8_lossy(&o.stdout)))
        .unwrap_or_default()
}

const MOUNTED_FS: [&str; 24] = [
    "ext2", "ext3", "ext4", "btrfs", "xfs", "f2fs", "ntfs", "ntfs3", "fuseblk", "vfat", "msdos", "exfat", "zfs",
    "jfs", "reiserfs", "udf", "iso9660", "hfsplus", "apfs", "bcachefs", "nfs", "nfs4", "cifs", "fuse.sshfs",
];
const MOUNTABLE_FS: [&str; 14] =
    ["vfat", "exfat", "ntfs", "ext2", "ext3", "ext4", "btrfs", "xfs", "f2fs", "udf", "iso9660", "hfsplus", "jfs", "reiserfs"];

fn human_label(b: &BlockDev) -> String {
    if !b.label.is_empty() {
        return b.label.clone();
    }
    format!("{} {}", format_size(b.size).replace(".0", ""), if b.rm || b.hotplug { "Removable media" } else { "Volume" })
}

/// Pure part of device discovery so it can be tested with captured `lsblk` and `/proc/mounts` text.
pub fn build_drives(
    mounts: &str,
    blocks: &[BlockDev],
    labels: &HashMap<PathBuf, String>,
    stat: &dyn Fn(&str) -> Option<(u64, u64)>,
) -> Vec<Drive> {
    let mut out: Vec<Drive> = Vec::new();
    for line in mounts.lines() {
        let mut f = line.split_whitespace();
        let (Some(dev), Some(mp), Some(fstype)) = (f.next(), f.next(), f.next()) else { continue };
        if !MOUNTED_FS.contains(&fstype) {
            continue;
        }
        let mp = mp.replace("\\040", " ");
        let blk = blocks.iter().find(|b| b.path == dev);
        let removable = blk.is_some_and(|b| b.rm || b.hotplug);
        let interesting = mp == "/"
            || mp == "/home"
            || mp.starts_with("/run/media/")
            || mp.starts_with("/media/")
            || mp.starts_with("/mnt/")
            || removable;
        if !interesting
            || out.iter().any(|d| d.path == Path::new(&mp) || (d.device.as_deref() == Some(dev) && dev.starts_with('/')))
        {
            continue;
        }
        let Some((free, total)) = stat(&mp) else { continue };
        if total == 0 {
            continue;
        }
        let dev_real = fs::canonicalize(dev).unwrap_or_else(|_| PathBuf::from(dev));
        let name = blk
            .filter(|b| !b.label.is_empty())
            .map(|b| b.label.clone())
            .or_else(|| labels.get(&dev_real).cloned())
            .unwrap_or_else(|| {
                if mp == "/" {
                    "Local disk".into()
                } else {
                    Path::new(&mp).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or(mp.clone())
                }
            });
        out.push(Drive {
            name: name.into(),
            path: PathBuf::from(&mp),
            total,
            free,
            device: dev.starts_with('/').then(|| dev.to_string()),
            parent: blk.filter(|b| !b.pkname.is_empty()).map(|b| format!("/dev/{}", b.pkname)),
            mounted: true,
            removable,
            remote: matches!(fstype, "nfs" | "nfs4" | "cifs" | "fuse.sshfs"),
        });
    }
    // Plugged in but not mounted (KDE does not auto-mount): offer them like Dolphin does.
    for b in blocks {
        let hot = b.rm || b.hotplug;
        if !hot || !b.mountpoint.is_empty() || b.size == 0 || !MOUNTABLE_FS.contains(&b.fstype.as_str()) {
            continue;
        }
        if !(b.kind == "part" || b.kind == "disk" || b.kind == "rom") || out.iter().any(|d| d.device.as_deref() == Some(&b.path)) {
            continue;
        }
        out.push(Drive {
            name: human_label(b).into(),
            path: PathBuf::new(),
            total: b.size,
            free: 0,
            device: Some(b.path.clone()),
            parent: if b.pkname.is_empty() { Some(b.path.clone()) } else { Some(format!("/dev/{}", b.pkname)) },
            mounted: false,
            removable: true,
            remote: false,
        });
    }
    out
}

fn gvfs_dir() -> Option<PathBuf> {
    let rt = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from)?;
    let p = rt.join("gvfs");
    p.is_dir().then_some(p)
}

/// Phones (MTP), network shares (SMB/SFTP) mounted through GVfs show up as FUSE directories.
fn gvfs_drives() -> Vec<Drive> {
    let Some(dir) = gvfs_dir() else { return Vec::new() };
    let Ok(rd) = fs::read_dir(dir) else { return Vec::new() };
    rd.flatten()
        .map(|e| {
            let raw = e.file_name().to_string_lossy().into_owned();
            let (scheme, rest) = raw.split_once(':').unwrap_or(("", &raw));
            let host = rest
                .split(',')
                .find_map(|kv| kv.strip_prefix("host=").or_else(|| kv.strip_prefix("server=")))
                .unwrap_or(rest);
            let host = percent_decode(host).replace('_', " ");
            let phone = scheme == "mtp" || scheme == "gphoto2";
            Drive {
                name: if scheme.is_empty() { host } else { format!("{host} ({scheme})") }.into(),
                path: e.path(),
                total: 0,
                free: 0,
                device: None,
                parent: None,
                mounted: true,
                removable: phone,
                remote: !phone,
            }
        })
        .collect()
}

pub fn drives() -> Vec<Drive> {
    let blocks = lsblk();
    let mounts = fs::read_to_string("/proc/mounts").unwrap_or_default();
    let mut labels: HashMap<PathBuf, String> = HashMap::new();
    if let Ok(rd) = fs::read_dir("/dev/disk/by-label") {
        for e in rd.flatten() {
            if let Ok(dev) = fs::canonicalize(e.path()) {
                labels.insert(dev, e.file_name().to_string_lossy().replace("\\x20", " "));
            }
        }
    }
    let stat = |mp: &str| rustix::fs::statvfs(mp).ok().map(|st| (st.f_bavail * st.f_frsize, st.f_blocks * st.f_frsize));
    let mut v = build_drives(&mounts, &blocks, &labels, &stat);
    v.extend(gvfs_drives());
    v.extend(kdeconnect_drives());
    v
}

fn qdbus_bin() -> Option<PathBuf> {
    which("qdbus6").or_else(|| which("qdbus"))
}

fn qdbus_call(args: &[&str]) -> Option<String> {
    let bin = qdbus_bin()?;
    let out = Command::new(bin).args(args).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn kdeconnect_id(dev: &str) -> Option<&str> {
    dev.strip_prefix("kdeconnect:")
}

fn kdeconnect_sftp_path(id: &str) -> String {
    format!("/modules/kdeconnect/devices/{id}/sftp")
}

fn kdeconnect_mounted_path(id: &str) -> Option<PathBuf> {
    let sftp = kdeconnect_sftp_path(id);
    let mounted = qdbus_call(&["org.kde.kdeconnect", &sftp, "org.kde.kdeconnect.device.sftp.isMounted"])?;
    if mounted != "true" {
        return None;
    }
    let mp = qdbus_call(&["org.kde.kdeconnect", &sftp, "org.kde.kdeconnect.device.sftp.mountPoint"])?;
    let path = PathBuf::from(mp);
    path.is_dir().then_some(path)
}

/// Paired, reachable phones from KDE Connect. Dolphin lists these under Devices.
fn kdeconnect_drives() -> Vec<Drive> {
    let Some(list) = qdbus_call(&[
        "org.kde.kdeconnect",
        "/modules/kdeconnect",
        "org.kde.kdeconnect.daemon.devices",
        "true",
        "true",
    ]) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for id in list.lines().map(str::trim).filter(|s| !s.is_empty()) {
        let device_path = format!("/modules/kdeconnect/devices/{id}");
        let name = qdbus_call(&["org.kde.kdeconnect", &device_path, "org.kde.kdeconnect.device.name"])
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Phone".into());
        let mounted = kdeconnect_mounted_path(id);
        out.push(Drive {
            name: name.into(),
            path: mounted.clone().unwrap_or_default(),
            total: 0,
            free: 0,
            device: Some(format!("kdeconnect:{id}")),
            parent: None,
            mounted: mounted.is_some(),
            removable: true,
            remote: false,
        });
    }
    out
}

fn mount_kdeconnect(id: &str) -> Result<PathBuf, String> {
    if let Some(path) = kdeconnect_mounted_path(id) {
        return Ok(path);
    }
    let sftp = kdeconnect_sftp_path(id);
    let ok = qdbus_call(&["org.kde.kdeconnect", &sftp, "org.kde.kdeconnect.device.sftp.mountAndWait"])
        .ok_or_else(|| "KDE Connect is not running".to_string())?;
    if ok != "true" {
        let err = qdbus_call(&["org.kde.kdeconnect", &sftp, "org.kde.kdeconnect.device.sftp.getMountError"]).unwrap_or_default();
        return Err(if err.is_empty() { "Couldn't mount the phone".into() } else { err });
    }
    kdeconnect_mounted_path(id).ok_or_else(|| "Phone mounted, but the folder is missing".into())
}

fn unmount_kdeconnect(id: &str) -> Result<(), String> {
    let sftp = kdeconnect_sftp_path(id);
    qdbus_call(&["org.kde.kdeconnect", &sftp, "org.kde.kdeconnect.device.sftp.unmount"])
        .map(|_| ())
        .ok_or_else(|| "Couldn't unmount the phone".into())
}

/// Changes whenever a device appears, disappears or is (un)mounted.
pub fn device_signature() -> String {
    let mi = fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
    let mut names: Vec<String> = fs::read_dir("/sys/class/block")
        .map(|rd| rd.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect())
        .unwrap_or_default();
    if let Some(g) = gvfs_dir() {
        if let Ok(rd) = fs::read_dir(g) {
            names.extend(rd.flatten().map(|e| format!("gvfs:{}", e.file_name().to_string_lossy())));
        }
    }
    if let Some(list) = qdbus_call(&[
        "org.kde.kdeconnect",
        "/modules/kdeconnect",
        "org.kde.kdeconnect.daemon.devices",
        "true",
        "true",
    ]) {
        for id in list.lines().map(str::trim).filter(|s| !s.is_empty()) {
            let mounted = kdeconnect_mounted_path(id).is_some();
            names.push(format!("kdeconnect:{id}:{mounted}"));
        }
    }
    names.sort();
    format!("{:x}|{}", md5::compute(mi.as_bytes()), names.join(","))
}

/// "Mounted /dev/sdb1 at /run/media/six/MY USB." -> "/run/media/six/MY USB"
pub fn parse_mounted_path(out: &str) -> Option<PathBuf> {
    let at = out.find(" at ")?;
    let p = out[at + 4..].trim().trim_end_matches('.').trim();
    (!p.is_empty()).then(|| PathBuf::from(p))
}

fn tool_error(o: &std::process::Output) -> String {
    let e = String::from_utf8_lossy(&o.stderr);
    let first = e.lines().find(|l| !l.trim().is_empty()).unwrap_or("operation failed").trim();
    first.trim_start_matches("Error mounting ").trim_start_matches("Error unmounting ").to_string()
}

/// Mounts through udisks (the same service Dolphin uses), so no root is needed.
pub fn mount_device(dev: &str) -> Result<PathBuf, String> {
    if let Some(id) = kdeconnect_id(dev) {
        return mount_kdeconnect(id);
    }
    if which("udisksctl").is_some() {
        let o = Command::new("udisksctl")
            .args(["mount", "--no-user-interaction", "-b", dev])
            .output()
            .map_err(|e| e.to_string())?;
        if o.status.success() {
            return parse_mounted_path(&String::from_utf8_lossy(&o.stdout)).ok_or_else(|| "mounted, but couldn't find where".into());
        }
        let msg = tool_error(&o);
        // "already mounted" is not an error for our purposes
        if let Some(p) = String::from_utf8_lossy(&o.stderr).split("mounted at `").nth(1).and_then(|r| r.split('\'').next()) {
            return Ok(PathBuf::from(p));
        }
        return Err(msg);
    }
    if which("gio").is_some() {
        let o = Command::new("gio").args(["mount", "-d", dev]).output().map_err(|e| e.to_string())?;
        if o.status.success() {
            let mounts = fs::read_to_string("/proc/mounts").unwrap_or_default();
            for line in mounts.lines() {
                let mut f = line.split_whitespace();
                if f.next() == Some(dev) {
                    if let Some(mp) = f.next() {
                        return Ok(PathBuf::from(mp.replace("\\040", " ")));
                    }
                }
            }
        }
        return Err(tool_error(&o));
    }
    Err("Mounting needs udisks2 (udisksctl) or gio".into())
}

pub fn unmount_device(dev: &str, power_off: Option<&str>) -> Result<(), String> {
    if let Some(id) = kdeconnect_id(dev) {
        return unmount_kdeconnect(id);
    }
    if which("udisksctl").is_none() {
        return Err("Unmounting needs udisks2 (udisksctl)".into());
    }
    let o = Command::new("udisksctl")
        .args(["unmount", "--no-user-interaction", "-b", dev])
        .output()
        .map_err(|e| e.to_string())?;
    if !o.status.success() {
        return Err(tool_error(&o));
    }
    if let Some(parent) = power_off {
        // Failing to power off (e.g. an internal disk) is harmless: the volume is unmounted.
        let _ = Command::new("udisksctl").args(["power-off", "--no-user-interaction", "-b", parent]).output();
    }
    Ok(())
}

// ----------------------------------------------------------------------------------------------
// File operations
// ----------------------------------------------------------------------------------------------

pub fn unique_dest(dir: &Path, name: &str, is_dir: bool) -> PathBuf {
    let first = dir.join(name);
    if fs::symlink_metadata(&first).is_err() {
        return first;
    }
    let p = Path::new(name);
    let (stem, ext) = if is_dir {
        (name.to_string(), String::new())
    } else {
        (
            p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| name.into()),
            p.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default(),
        )
    };
    (2..).map(|n| dir.join(format!("{stem} ({n}){ext}"))).find(|c| fs::symlink_metadata(c).is_err()).unwrap()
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

fn displace_existing(path: &Path, displaced: &mut Vec<Displaced>) -> io::Result<()> {
    if !path_present(path) {
        return Ok(());
    }
    if trash::delete(path).is_ok() {
        if let Some(id) = newest_trash_id(path) {
            displaced.push(Displaced::Trash { original: path.to_path_buf(), id });
            return Ok(());
        }
    }
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "item".into());
    let backup = unique_dest(parent, &format!(".{name}.kfiles-replaced"), false);
    fs::rename(path, &backup)?;
    displaced.push(Displaced::Aside { backup, original: path.to_path_buf() });
    Ok(())
}

fn newest_trash_id(path: &Path) -> Option<std::ffi::OsString> {
    let items = trash::os_limited::list().ok()?;
    items
        .into_iter()
        .filter(|item| item.original_path() == path)
        .max_by_key(|item| item.time_deleted)
        .map(|item| item.id)
}

fn restore_one(item: &Displaced) -> Result<(), String> {
    match item {
        Displaced::Trash { original, id } => {
            let items = trash::os_limited::list().map_err(|e| e.to_string())?;
            let Some(found) = items.into_iter().find(|item| item.id == *id) else {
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
fn clear_replacement(path: &Path) -> Result<(), String> {
    if !path_present(path) {
        return Ok(());
    }
    if trash::delete(path).is_ok() {
        return Ok(());
    }
    remove_all(path).map_err(|e| e.to_string())
}

fn restore_displaced(items: &[Displaced]) -> Result<(), String> {
    for item in items.iter().rev() {
        restore_one(item)?;
    }
    Ok(())
}

/// Puts back replaced items whose destination is empty again, after a failed transfer.
fn restore_missing_displaced(items: &[Displaced]) {
    for item in items.iter().rev() {
        if !path_present(item.original()) {
            let _ = restore_one(item);
        }
    }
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

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Conflict {
    KeepBoth,
    Replace,
    Skip,
}

/// Names from `items` that already exist in `dest` (and would clash).
pub fn find_conflicts(items: &[PathBuf], dest: &Path, cut: bool) -> Vec<String> {
    items
        .iter()
        .filter_map(|src| {
            let name = src.file_name()?.to_string_lossy().into_owned();
            if cut && src.parent() == Some(dest) {
                return None;
            }
            fs::symlink_metadata(dest.join(&name)).ok().map(|_| name)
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
    let tmp = dst.with_file_name(format!(
        ".{}.kfiles-partial-{}",
        dst.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "file".into()),
        std::process::id()
    ));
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
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// Copies `src` to exactly `dst`. With `replace`, existing files are overwritten and folders merged.
fn copy_with(src: &Path, dst: &Path, replace: bool, prog: &OpProgress, displaced: &mut Vec<Displaced>, created: &mut Vec<PathBuf>) -> io::Result<()> {
    if prog.wait_if_paused() {
        return Err(cancelled_err());
    }
    let meta = fs::symlink_metadata(src)?;
    if unsupported_special(&meta) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "can't copy this kind of file"));
    }
    let dst_existed = path_present(dst);
    if meta.file_type().is_symlink() {
        if replace && dst_existed {
            displace_existing(dst, displaced)?;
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
                    displace_existing(dst, displaced)?;
                } else {
                    remove_all(dst)?;
                }
                fs::create_dir(dst)?;
            }
            Err(_) => fs::create_dir(dst)?,
        }
        for e in fs::read_dir(src)? {
            let e = e?;
            copy_with(&e.path(), &dst.join(e.file_name()), replace, prog, displaced, created)?;
        }
        let _ = fs::set_permissions(dst, meta.permissions());
        if !merging && !dst_existed {
            created.push(dst.to_path_buf());
        }
        return Ok(());
    }
    if replace && dst_existed {
        displace_existing(dst, displaced)?;
    }
    copy_file_chunked(src, dst, prog)?;
    if !dst_existed {
        created.push(dst.to_path_buf());
    }
    Ok(())
}

fn move_one(src: &Path, dst: &Path, prog: &OpProgress, displaced: &mut Vec<Displaced>, created: &mut Vec<PathBuf>) -> io::Result<()> {
    match fs::rename(src, dst) {
        Ok(()) => {
            prog.add(total_size(&[dst.to_path_buf()]).0);
            Ok(())
        }
        Err(e) if e.kind() == io::ErrorKind::CrossesDevices => {
            copy_with(src, dst, false, prog, displaced, created)?;
            remove_all(src)
        }
        Err(e) => Err(e),
    }
}

fn merge_move_dir(src: &Path, dst: &Path, replace: bool, prog: &OpProgress, displaced: &mut Vec<Displaced>, moved: &mut Vec<(PathBuf, PathBuf)>) -> io::Result<()> {
    for e in fs::read_dir(src)? {
        let e = e?;
        let child_src = e.path();
        let child_dst = dst.join(e.file_name());
        let src_dir = fs::symlink_metadata(&child_src).map(|m| m.is_dir()).unwrap_or(false);
        let dst_dir = fs::symlink_metadata(&child_dst).map(|m| m.is_dir()).unwrap_or(false);
        if path_present(&child_dst) && src_dir && dst_dir {
            merge_move_dir(&child_src, &child_dst, replace, prog, displaced, moved)?;
            continue;
        }
        if path_present(&child_dst) {
            if !replace {
                return Err(io::Error::new(io::ErrorKind::AlreadyExists, "destination exists"));
            }
            displace_existing(&child_dst, displaced)?;
        }
        let mut created = Vec::new();
        move_one(&child_src, &child_dst, prog, displaced, &mut created)?;
        moved.push((child_src, child_dst));
    }
    fs::remove_dir(src)
}

fn move_with(src: &Path, dst: &Path, replace: bool, prog: &OpProgress, displaced: &mut Vec<Displaced>, moved: &mut Vec<(PathBuf, PathBuf)>) -> io::Result<()> {
    let mut dst_exists = path_present(dst);
    let src_is_dir = fs::symlink_metadata(src).map(|m| m.is_dir()).unwrap_or(false);
    let dst_is_dir = fs::symlink_metadata(dst).map(|m| m.is_dir()).unwrap_or(false);
    if src_is_dir && dst_exists && dst_is_dir {
        if folder_contains(src, dst) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "can't move a folder into itself"));
        }
        return merge_move_dir(src, dst, replace, prog, displaced, moved);
    }
    // Move the old file aside before rename, which would otherwise overwrite it with no undo.
    if replace && dst_exists {
        displace_existing(dst, displaced)?;
        dst_exists = false;
    }
    let mut created = Vec::new();
    if dst_exists {
        copy_with(src, dst, replace, prog, displaced, &mut created)?;
        remove_all(src)?;
    } else {
        move_one(src, dst, prog, displaced, &mut created)?;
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
    for src in items {
        if prog.wait_if_paused() {
            restore_missing_displaced(&displaced);
            return Transfer { pairs, moved, created, displaced, error: None, cancelled: true };
        }
        let Some(name) = src.file_name().map(|n| n.to_string_lossy().into_owned()) else { continue };
        if cut && src.parent() == Some(dest_dir) {
            continue;
        }
        let is_dir = fs::symlink_metadata(src).map(|m| m.is_dir()).unwrap_or(false);
        if is_dir && folder_contains(src, dest_dir) {
            restore_missing_displaced(&displaced);
            let verb = if cut { "move" } else { "copy" };
            return Transfer { pairs, moved, created, displaced, error: Some(format!("Can't {verb} \"{name}\" into itself")), cancelled: false };
        }
        let target = dest_dir.join(&name);
        let exists = fs::symlink_metadata(&target).is_ok();
        let (dst, replace) = if exists {
            match policy {
                Conflict::KeepBoth => (unique_dest(dest_dir, &name, is_dir), false),
                Conflict::Replace => (target, true),
                Conflict::Skip => {
                    prog.add(total_size(std::slice::from_ref(src)).0);
                    continue;
                }
            }
        } else {
            (target, false)
        };
        if dst == *src {
            continue;
        }
        if let Ok(mut c) = prog.current.lock() {
            *c = name.clone();
        }
        let res = if cut {
            move_with(src, &dst, replace, prog, &mut displaced, &mut moved)
        } else {
            copy_with(src, &dst, replace, prog, &mut displaced, &mut created)
        };
        match res {
            Ok(()) => {
                pairs.push((src.clone(), dst));
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {
                restore_missing_displaced(&displaced);
                return Transfer { pairs, moved, created, displaced, error: None, cancelled: true };
            }
            Err(e) => {
                restore_missing_displaced(&displaced);
                return Transfer { pairs, moved, created, displaced, error: Some(format!("\"{name}\": {e}")), cancelled: false };
            }
        }
    }
    Transfer { pairs, moved, created, displaced, error: None, cancelled: false }
}

#[derive(Clone)]
pub enum Undo {
    Rename { from: PathBuf, to: PathBuf },
    Moved(Vec<(PathBuf, PathBuf)>),
    MovedOver { pairs: Vec<(PathBuf, PathBuf)>, displaced: Vec<Displaced> },
    Copied(Vec<PathBuf>),
    CopiedOver { created: Vec<PathBuf>, displaced: Vec<Displaced> },
    Created(PathBuf),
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

fn undo_copy(paths: &[PathBuf], displaced: &[Displaced]) -> Result<(), String> {
    // The replacement is still sitting on the old path. Move it away before the
    // displaced original is restored, otherwise restore would refuse or collide.
    for item in displaced {
        clear_replacement(item.original())?;
    }
    // Trash deepest paths first so a created folder is not removed before its children
    // have already been listed. Missing paths were already undone.
    let mut paths = paths.to_vec();
    paths.sort_by_key(|p| std::cmp::Reverse(p.components().count()));
    for p in &paths {
        if path_present(p) {
            trash::delete(p).map_err(|e| e.to_string())?;
        }
    }
    restore_displaced(displaced)?;
    Ok(())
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
            let prog = OpProgress::default();
            for (src, dst) in &pairs {
                if let Some(parent) = dst.parent() {
                    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                }
                move_with(src, dst, true, &prog, &mut displaced, &mut moved).map_err(|e| e.to_string())?;
            }
            Ok((Undo::MovedOver { pairs: moved, displaced }, "Redid move".into()))
        }
        Undo::Copied(paths) => {
            restore_from_trash(&paths)?;
            Ok((Undo::Copied(paths), "Redid copy".into()))
        }
        Undo::CopiedOver { created, displaced: previous } => {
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
            for p in &paths {
                if path_present(p) {
                    displace_existing(p, &mut displaced).map_err(|e| e.to_string())?;
                }
            }
            restore_from_trash(&paths)?;
            Ok((Undo::CopiedOver { created: paths, displaced }, "Redid copy".into()))
        }
        Undo::Created(p) => {
            restore_from_trash(std::slice::from_ref(&p))?;
            Ok((Undo::Created(p), "Redid create".into()))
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

pub fn perform_undo(u: Undo) -> Result<String, String> {
    match u {
        Undo::Rename { from, to } => {
            undo_rename(&from, &to)?;
            Ok("Undid rename".into())
        }
        Undo::Renames(pairs) => {
            for (from, to) in pairs.iter().rev() {
                undo_rename(from, to)?;
            }
            Ok("Undid rename".into())
        }
        Undo::Moved(pairs) => {
            undo_move(&pairs, &[])?;
            Ok("Undid move".into())
        }
        Undo::MovedOver { pairs, displaced } => {
            undo_move(&pairs, &displaced)?;
            Ok("Undid move".into())
        }
        Undo::Copied(paths) => {
            undo_copy(&paths, &[])?;
            Ok("Undid copy".into())
        }
        Undo::CopiedOver { created, displaced } => {
            undo_copy(&created, &displaced)?;
            Ok("Undid copy".into())
        }
        Undo::Created(p) => {
            trash::delete(&p).map_err(|e| e.to_string())?;
            Ok("Undid create".into())
        }
        Undo::Trashed(paths) => {
            restore_from_trash(&paths)?;
            Ok("Restored from Trash".into())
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
    let items = trash::os_limited::list().unwrap_or_default();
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
                let _ = fs::rename(staged_path, orig);
            }
            return Err(format!("Couldn't rename {}: {e}", from.display()));
        }
        staged.push((from.clone(), tmp, to.clone()));
    }
    let mut done = Vec::new();
    for (from, tmp, to) in &staged {
        if let Err(e) = fs::rename(tmp, to) {
            let _ = fs::rename(tmp, from);
            for (orig, staged_path, dest) in staged.iter().rev() {
                if dest == to {
                    continue;
                }
                if path_present(dest) {
                    let _ = fs::rename(dest, orig);
                } else if path_present(staged_path) {
                    let _ = fs::rename(staged_path, orig);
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
            let name = item.file_name().to_string_lossy().into_owned();
            if !show_hidden && name.starts_with('.') {
                continue;
            }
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
// External tools: terminal, archives
// ----------------------------------------------------------------------------------------------

fn which(bin: &str) -> Option<PathBuf> {
    std::env::var_os("PATH")?.to_str()?.split(':').map(|d| Path::new(d).join(bin)).find(|p| p.is_file())
}

pub fn has_tool(bin: &str) -> bool {
    which(bin).is_some()
}

pub fn is_audio(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase()).as_deref(),
        Some("mp3" | "flac" | "ogg" | "oga" | "opus" | "wav" | "aac" | "m4a" | "wma" | "aiff" | "aif" | "ape" | "wv")
    )
}

pub fn is_video(path: &Path) -> bool {
    thumb_kind(path) == Some(ThumbKind::Video)
}

pub fn is_media(path: &Path) -> bool {
    is_audio(path) || is_video(path)
}

/// Launch a GUI helper without waiting for it to exit.
pub fn spawn_with_path(bin: &str, path: &Path) -> Result<(), String> {
    if which(bin).is_none() && !Path::new(bin).is_file() {
        return Err(format!("{bin} is not installed"));
    }
    Command::new(bin).arg(path).spawn().map(|_| ()).map_err(|e| format!("Couldn't start {bin}: {e}"))
}

pub fn first_tool(cands: &[&'static str]) -> Option<&'static str> {
    cands.iter().copied().find(|b| has_tool(b))
}

/// MediaInfo for Properties. Videos keep every General, Video and Audio field, in MediaInfo's order.
#[derive(Clone, Default)]
pub struct MediaDetails {
    pub rows: Vec<(String, String)>,
    pub sections: Vec<(String, Vec<(String, String)>)>,
}

impl MediaDetails {
    pub fn has_video(&self) -> bool {
        self.sections.iter().any(|(title, _)| title == "Video" || title.starts_with("Video "))
    }
}

pub fn mediainfo_details(path: &Path) -> MediaDetails {
    if !has_tool("mediainfo") {
        return MediaDetails::default();
    }
    let raw = cmd_stdout(Command::new("mediainfo").arg(path)).unwrap_or_default();
    let mut rows = parse_mediainfo(&raw);
    if let Some(pix) = ffprobe_pix_fmt(path) {
        if !rows.iter().any(|(k, _)| k == "Pixel format") {
            let at = rows.iter().position(|(k, _)| k.starts_with("Video codec")).map(|i| i + 1).unwrap_or(rows.len());
            rows.insert(at, ("Pixel format".into(), pix));
        }
    }
    MediaDetails { rows, sections: parse_mediainfo_sections(&raw) }
}

/// Full MediaInfo sections, keeping each field in the order MediaInfo printed it.
pub fn parse_mediainfo_sections(raw: &str) -> Vec<(String, Vec<(String, String)>)> {
    let mut sections = Vec::new();
    let mut title = String::new();
    let mut rows = Vec::new();
    let flush = |title: &str, rows: &mut Vec<(String, String)>, sections: &mut Vec<(String, Vec<(String, String)>)>| {
        if title.is_empty() || rows.is_empty() {
            rows.clear();
            return;
        }
        sections.push((title.to_string(), std::mem::take(rows)));
    };
    for line in raw.lines() {
        let line = line.trim_end();
        if line.trim().is_empty() {
            continue;
        }
        if let Some((k, v)) = line.split_once(':') {
            let k = k.trim();
            let v = v.trim();
            if !k.is_empty() && !v.is_empty() && !title.is_empty() {
                rows.push((k.to_string(), v.to_string()));
            }
        } else {
            flush(&title, &mut rows, &mut sections);
            title = line.trim().to_string();
        }
    }
    flush(&title, &mut rows, &mut sections);
    sections
}

fn ffprobe_pix_fmt(path: &Path) -> Option<String> {
    if !has_tool("ffprobe") {
        return None;
    }
    let out = cmd_stdout(
        Command::new("ffprobe")
            .args(["-v", "error", "-select_streams", "v:0", "-show_entries", "stream=pix_fmt", "-of", "default=nw=1:nk=1"])
            .arg(path),
    )?;
    let pix = out.lines().next()?.trim();
    (!pix.is_empty() && pix != "unknown").then(|| pix.to_string())
}

pub fn parse_mediainfo(raw: &str) -> Vec<(String, String)> {
    let mut section = "";
    let mut general = std::collections::BTreeMap::new();
    let mut videos = Vec::new();
    let mut audios = Vec::new();
    let mut images = Vec::new();
    let mut current = std::collections::BTreeMap::new();
    let flush = |section: &str, current: &mut std::collections::BTreeMap<String, String>, videos: &mut Vec<_>, audios: &mut Vec<_>, images: &mut Vec<_>, general: &mut std::collections::BTreeMap<String, String>| {
        if current.is_empty() {
            return;
        }
        let map = std::mem::take(current);
        match section {
            "Video" => videos.push(map),
            "Audio" => audios.push(map),
            "Image" => images.push(map),
            "General" => *general = map,
            _ => {}
        }
    };
    for line in raw.lines() {
        let line = line.trim_end();
        if line.is_empty() {
            continue;
        }
        if let Some((k, v)) = line.split_once(':') {
            let k = k.trim();
            let v = v.trim();
            if !k.is_empty() && !v.is_empty() {
                current.insert(k.to_string(), v.to_string());
            }
        } else {
            flush(section, &mut current, &mut videos, &mut audios, &mut images, &mut general);
            section = line.split('#').next().unwrap_or(line).trim();
        }
    }
    flush(section, &mut current, &mut videos, &mut audios, &mut images, &mut general);

    let take = |map: &std::collections::BTreeMap<String, String>, key: &str| map.get(key).cloned();
    let digits = |s: &str| s.chars().filter(|c| c.is_ascii_digit()).collect::<String>();
    let mut rows = Vec::new();
    if let Some(v) = take(&general, "Format") {
        rows.push(("Container".into(), v));
    }
    if let Some(v) = take(&general, "Duration") {
        rows.push(("Duration".into(), v));
    }
    if let Some(v) = take(&general, "Overall bit rate") {
        rows.push(("Overall bit rate".into(), v));
    }
    let push_stream = |rows: &mut Vec<(String, String)>, label: &str, map: &std::collections::BTreeMap<String, String>, n: usize, total: usize| {
        let suffix = if total > 1 { format!(" {n}") } else { String::new() };
        if let (Some(w), Some(h)) = (take(map, "Width"), take(map, "Height")) {
            let w = digits(&w);
            let h = digits(&h);
            if !w.is_empty() && !h.is_empty() {
                rows.push((format!("Resolution{suffix}"), format!("{w} × {h}")));
            }
        }
        if let Some(v) = take(map, "Format") {
            rows.push((format!("{label}{suffix}"), v));
        }
        if let Some(v) = take(map, "Format profile") {
            rows.push((format!("Profile{suffix}"), v));
        }
        if let Some(v) = take(map, "Frame rate") {
            rows.push((format!("Frame rate{suffix}"), v));
        }
        if let Some(v) = take(map, "Display aspect ratio") {
            rows.push((format!("Aspect ratio{suffix}"), v));
        }
        if label != "Audio codec" {
            if let Some(v) = take(map, "Bit depth") {
                rows.push((format!("Bit depth{suffix}"), v));
            }
        }
        if let Some(v) = take(map, "Color primaries").or_else(|| take(map, "Color space")) {
            rows.push((format!("Color space{suffix}"), v));
        }
        if let Some(v) = take(map, "HDR format") {
            rows.push((format!("HDR{suffix}"), v));
        }
        if let Some(v) = take(map, "Compression mode") {
            rows.push((format!("Compression{suffix}"), v));
        }
        if let Some(v) = take(map, "Channel(s)") {
            rows.push((format!("Channels{suffix}"), v));
        }
        if let Some(v) = take(map, "Sampling rate") {
            rows.push((format!("Sample rate{suffix}"), v));
        }
        if let Some(v) = take(map, "Bit rate") {
            rows.push((format!("Bit rate{suffix}"), v));
        }
        if let Some(v) = take(map, "Language") {
            rows.push((format!("Language{suffix}"), v));
        }
    };
    for (i, map) in videos.iter().enumerate() {
        push_stream(&mut rows, "Video codec", map, i + 1, videos.len());
    }
    for (i, map) in audios.iter().enumerate() {
        push_stream(&mut rows, "Audio codec", map, i + 1, audios.len());
    }
    for (i, map) in images.iter().enumerate() {
        push_stream(&mut rows, "Image format", map, i + 1, images.len());
    }
    rows
}

/// Freedesktop icon name for a command, taken from the first matching .desktop file.
pub fn icon_for_bin(bin: &str) -> Option<String> {
    static CACHE: LazyLock<Mutex<HashMap<String, Option<String>>>> = LazyLock::new(Default::default);
    if let Some(hit) = CACHE.lock().ok().and_then(|c| c.get(bin).cloned()) {
        return hit;
    }
    let found = data_dirs().into_iter().find_map(|dir| {
        let apps = dir.join("applications");
        let entries = fs::read_dir(apps).ok()?;
        for ent in entries.flatten() {
            let path = ent.path();
            if path.extension().and_then(|e| e.to_str()) != Some("desktop") {
                continue;
            }
            let Ok(raw) = fs::read_to_string(&path) else { continue };
            let mut in_entry = false;
            let mut exec = None;
            let mut icon = None;
            for line in raw.lines() {
                let line = line.trim();
                if line.starts_with('[') {
                    if in_entry {
                        break;
                    }
                    in_entry = line == "[Desktop Entry]";
                    continue;
                }
                if !in_entry {
                    continue;
                }
                if let Some((k, v)) = line.split_once('=') {
                    match k {
                        "Exec" => exec = Some(v.to_string()),
                        "Icon" => icon = Some(v.to_string()),
                        _ => {}
                    }
                }
            }
            let Some(exec) = exec else { continue };
            let parts = split_exec(&exec);
            let Some(first) = parts.first() else { continue };
            let name = Path::new(first).file_name().and_then(|n| n.to_str()).unwrap_or(first);
            if name == bin {
                return icon.filter(|s| !s.is_empty());
            }
        }
        None
    });
    if let Ok(mut c) = CACHE.lock() {
        c.insert(bin.to_string(), found.clone());
    }
    found
}

pub fn hex_dump(path: &Path, max: usize) -> String {
    let mut buf = vec![0u8; max];
    let Ok(n) = fs::File::open(path).and_then(|mut f| f.read(&mut buf)) else {
        return "Couldn't read this file.".into();
    };
    buf.truncate(n);
    if buf.is_empty() {
        return "(empty file)".into();
    }
    let mut lines = Vec::new();
    for (i, chunk) in buf.chunks(16).enumerate() {
        let hex: Vec<String> = chunk.iter().map(|b| format!("{b:02x}")).collect();
        let ascii: String = chunk.iter().map(|b| if b.is_ascii_graphic() || *b == b' ' { *b as char } else { '.' }).collect();
        lines.push(format!("{:08x}  {:<48}  {ascii}", i * 16, hex.join(" ")));
    }
    if n == max {
        lines.push("…".into());
    }
    lines.join("\n")
}

pub fn extract_audio(path: &Path) -> Result<PathBuf, String> {
    if !has_tool("ffmpeg") {
        return Err("Install ffmpeg to extract audio".into());
    }
    let dir = path.parent().unwrap_or(path);
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("audio");
    let dest = unique_dest(dir, &format!("{stem}.m4a"), false);
    let ok = Command::new("ffmpeg")
        .args(["-y", "-i"])
        .arg(path)
        .args(["-vn", "-c:a", "aac", "-b:a", "192k"])
        .arg(&dest)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if ok && dest.is_file() {
        Ok(dest)
    } else {
        let _ = fs::remove_file(&dest);
        Err("Couldn't extract audio from this file".into())
    }
}

pub fn hash_one(path: &Path, kind: &str) -> Result<String, String> {
    let bin = match kind {
        "md5" => "md5sum",
        "sha1" => "sha1sum",
        "sha512" => "sha512sum",
        _ => "sha256sum",
    };
    hash_cmd(bin, path).ok_or_else(|| format!("Couldn't compute {kind}"))
}

/// Branch name, dirty-file count and per-path status for the Git work tree that contains `dir`.
#[derive(Clone, Debug)]
pub struct GitInfo {
    pub branch: String,
    pub dirty: usize,
    pub files: HashMap<PathBuf, String>,
}

impl GitInfo {
    /// Status of this path, or a folder mark when something inside it changed.
    pub fn status_for(&self, path: &Path) -> Option<String> {
        if let Some(code) = self.files.get(path) {
            return Some(code.clone());
        }
        if path.is_dir() && self.files.keys().any(|p| p.starts_with(path) && p != path) {
            return Some("•".into());
        }
        None
    }
}

/// Git porcelain quotes unusual names and writes non-ASCII bytes as octal escapes.
fn unquote_git_path(raw: &str) -> String {
    let raw = raw.trim();
    if !(raw.starts_with('"') && raw.ends_with('"') && raw.len() >= 2) {
        return raw.to_string();
    }
    let inner = &raw.as_bytes()[1..raw.len() - 1];
    let mut out = Vec::new();
    let mut i = 0;
    while i < inner.len() {
        if inner[i] == b'\\' && i + 1 < inner.len() {
            match inner[i + 1] {
                b'\\' => {
                    out.push(b'\\');
                    i += 2;
                }
                b'"' => {
                    out.push(b'"');
                    i += 2;
                }
                b't' => {
                    out.push(b'\t');
                    i += 2;
                }
                b'n' => {
                    out.push(b'\n');
                    i += 2;
                }
                b'0'..=b'7' if i + 3 < inner.len() => {
                    let oct = std::str::from_utf8(&inner[i + 1..i + 4]).unwrap_or("");
                    if let Ok(v) = u8::from_str_radix(oct, 8) {
                        out.push(v);
                        i += 4;
                    } else {
                        out.push(inner[i]);
                        i += 1;
                    }
                }
                other => {
                    out.push(other);
                    i += 2;
                }
            }
        } else {
            out.push(inner[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Git commands that only read a folder. `-c` overrides beat repo config, and
/// hooks, pagers, and fsmonitor are disabled so opening a copied project cannot
/// run a program named by that project.
fn git_readonly() -> Command {
    let mut cmd = Command::new("git");
    cmd.args([
        "--no-pager",
        "-c",
        "core.fsmonitor=false",
        "-c",
        "core.hooksPath=/dev/null",
        "-c",
        "core.pager=cat",
        "-c",
        "core.editor=true",
        "-c",
        "sequence.editor=true",
        "-c",
        "diff.external=",
    ]);
    cmd.env("GIT_OPTIONAL_LOCKS", "0");
    cmd.env("GIT_TERMINAL_PROMPT", "0");
    cmd
}

fn git_key_can_execute(key: &str, value: &str) -> bool {
    let key = key.to_ascii_lowercase();
    let value = value.trim();
    if key == "core.fsmonitor" {
        return !(value.is_empty() || value.eq_ignore_ascii_case("false") || value == "0");
    }
    if matches!(
        key.as_str(),
        "core.hookspath"
            | "core.sshcommand"
            | "core.gitproxy"
            | "core.alternaterefscommand"
            | "core.askpass"
            | "core.editor"
            | "sequence.editor"
            | "diff.external"
            | "gpg.program"
            | "uploadpack.packobjectshook"
            | "interactive.difffilter"
    ) {
        return !value.is_empty();
    }
    if key.starts_with("filter.") && (key.ends_with(".clean") || key.ends_with(".smudge") || key.ends_with(".process")) {
        return !value.is_empty();
    }
    if key.starts_with("diff.") && (key.ends_with(".command") || key.ends_with(".textconv")) {
        return !value.is_empty();
    }
    if key.starts_with("merge.") && key.ends_with(".driver") {
        return !value.is_empty();
    }
    if key.starts_with("trailer.") && key.ends_with(".command") {
        return !value.is_empty();
    }
    if key == "credential.helper" && value.starts_with('!') {
        return true;
    }
    if key.starts_with("submodule.") && key.ends_with(".update") && value.starts_with('!') {
        return true;
    }
    false
}

/// Repo-local config can name programs that `git status` will run, including clean
/// filters. A normal clone does not copy that config; an unzipped folder can.
fn git_repo_runs_commands(dir: &str) -> bool {
    let out = git_readonly()
        .args(["-C", dir, "config", "--local", "--includes", "--null", "--list"])
        .output();
    let Ok(out) = out else { return true };
    if !out.status.success() {
        return false;
    }
    for entry in out.stdout.split(|b| *b == 0) {
        if entry.is_empty() {
            continue;
        }
        let text = String::from_utf8_lossy(entry);
        let (key, value) = text.split_once('\n').unwrap_or((text.as_ref(), ""));
        if git_key_can_execute(key, value) {
            return true;
        }
    }
    false
}

pub fn git_snapshot(dir: &Path) -> Option<GitInfo> {
    which("git")?;
    let dir = dir.to_str()?;
    let root = git_readonly().args(["-C", dir, "rev-parse", "--show-toplevel"]).output().ok()?;
    if !root.status.success() {
        return None;
    }
    let toplevel = PathBuf::from(String::from_utf8_lossy(&root.stdout).trim());
    let top = toplevel.to_str()?;
    if git_repo_runs_commands(top) {
        return None;
    }
    let branch_out = git_readonly().args(["-C", top, "rev-parse", "--abbrev-ref", "HEAD"]).output().ok()?;
    let mut branch = String::from_utf8_lossy(&branch_out.stdout).trim().to_string();
    if branch.is_empty() || branch == "HEAD" {
        let short = git_readonly().args(["-C", top, "rev-parse", "--short", "HEAD"]).output().ok();
        branch = short
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "HEAD".into());
    }
    let status = git_readonly()
        .args(["-C", top, "--no-optional-locks", "status", "--porcelain", "-uall"])
        .output()
        .ok()?;
    if !status.status.success() {
        return None;
    }
    let mut files = HashMap::new();
    for line in String::from_utf8_lossy(&status.stdout).lines() {
        if line.len() < 4 {
            continue;
        }
        let code = line[..2].trim().to_string();
        let rest = line[3..].trim();
        let path = rest.rsplit_once(" -> ").map(|(_, n)| n).unwrap_or(rest);
        let path = unquote_git_path(path);
        files.insert(toplevel.join(path), if code.is_empty() { "?".into() } else { code });
    }
    Some(GitInfo { dirty: files.len(), branch, files })
}

/// Rotate a JPEG/PNG/WebP/GIF in place. Clockwise uses 90°, otherwise 270°.
pub fn rotate_image(path: &Path, clockwise: bool) -> Result<(), String> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    let tmp = path.with_extension(format!("kfiles-rot.{ext}"));
    let degrees = if clockwise { 90 } else { 270 };
    let ok = if matches!(ext.as_str(), "jpg" | "jpeg") && which("jpegtran").is_some() {
        Command::new("jpegtran")
            .args(["-rotate", &degrees.to_string(), "-copy", "all", "-outfile"])
            .arg(&tmp)
            .arg(path)
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    } else if which("ffmpeg").is_some() {
        let transpose = if clockwise { "transpose=1" } else { "transpose=2" };
        Command::new("ffmpeg")
            .args(["-y", "-i"])
            .arg(path)
            .args(["-vf", transpose])
            .arg(&tmp)
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    } else {
        return Err("Install ffmpeg or jpegtran to rotate images".into());
    };
    if !ok || !tmp.is_file() {
        let _ = fs::remove_file(&tmp);
        return Err("Couldn't rotate this image".into());
    }
    fs::rename(&tmp, path).map_err(|e| format!("Couldn't save the rotated image: {e}"))
}

pub fn set_wallpaper(path: &Path) -> Result<(), String> {
    let path = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    if which("plasma-apply-wallpaperimage").is_some() {
        let ok = Command::new("plasma-apply-wallpaperimage").arg(&path).status().map(|s| s.success()).unwrap_or(false);
        if ok {
            return Ok(());
        }
    }
    if which("gsettings").is_some() {
        let uri = format!("file://{}", path.display());
        let a = Command::new("gsettings").args(["set", "org.gnome.desktop.background", "picture-uri", &uri]).status();
        let b = Command::new("gsettings").args(["set", "org.gnome.desktop.background", "picture-uri-dark", &uri]).status();
        if a.map(|s| s.success()).unwrap_or(false) || b.map(|s| s.success()).unwrap_or(false) {
            return Ok(());
        }
    }
    if which("feh").is_some() {
        let ok = Command::new("feh").args(["--bg-fill"]).arg(&path).status().map(|s| s.success()).unwrap_or(false);
        if ok {
            return Ok(());
        }
    }
    Err("Couldn't set the wallpaper. On KDE, plasma-apply-wallpaperimage is used when it is installed.".into())
}

pub fn open_terminal(dir: &Path) -> bool {
    let mut tried = Vec::new();
    if let Some(pref) = crate::desktop::preferred_terminal() {
        tried.push(pref.clone());
        if which(&pref).is_some() || Path::new(&pref).is_file() {
            let args = crate::desktop::terminal_args(&pref, dir);
            if Command::new(&pref).args(args).current_dir(dir).spawn().is_ok() {
                return true;
            }
        }
    }
    let candidates: [(&str, Vec<String>); 7] = [
        ("konsole", vec!["--workdir".into(), dir.display().to_string()]),
        ("gnome-terminal", vec![format!("--working-directory={}", dir.display())]),
        ("kitty", vec!["--directory".into(), dir.display().to_string()]),
        ("alacritty", vec!["--working-directory".into(), dir.display().to_string()]),
        ("wezterm", vec!["start".into(), "--cwd".into(), dir.display().to_string()]),
        ("foot", vec!["-D".into(), dir.display().to_string()]),
        ("xterm", vec![]),
    ];
    for (bin, args) in candidates {
        if tried.iter().any(|t| t == bin) {
            continue;
        }
        if which(bin).is_some() {
            return Command::new(bin).args(args).current_dir(dir).spawn().is_ok();
        }
    }
    false
}

fn run(cmd: &mut Command) -> Result<(), String> {
    let out = cmd.output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).lines().next().unwrap_or("command failed").to_string())
    }
}

pub fn extract(archive: &Path) -> Result<PathBuf, String> {
    let parent = archive.parent().ok_or("no parent folder")?;
    let fname = archive.file_name().unwrap().to_string_lossy().into_owned();
    let mut stem = archive.file_stem().unwrap().to_string_lossy().into_owned();
    if stem.ends_with(".tar") {
        stem.truncate(stem.len() - 4);
    }
    let out = unique_dest(parent, &stem, true);
    fs::create_dir(&out).map_err(|e| e.to_string())?;
    let res = if which("bsdtar").is_some() {
        run(Command::new("bsdtar").arg("-xf").arg(archive).arg("-C").arg(&out))
    } else if fname.to_lowercase().ends_with(".zip") && which("unzip").is_some() {
        run(Command::new("unzip").arg("-q").arg(archive).arg("-d").arg(&out))
    } else if which("7z").is_some() {
        run(Command::new("7z").arg("x").arg(format!("-o{}", out.display())).arg(archive))
    } else {
        run(Command::new("tar").arg("-xf").arg(archive).arg("-C").arg(&out))
    };
    if let Err(e) = res {
        let _ = fs::remove_dir_all(&out);
        return Err(format!("Couldn't extract: {e}"));
    }
    Ok(out)
}

pub fn compress_as(paths: &[PathBuf], kind: &str) -> Result<PathBuf, String> {
    let parent = paths.first().and_then(|p| p.parent()).ok_or("nothing to compress")?.to_path_buf();
    let mixed = paths.iter().any(|p| p.parent() != Some(parent.as_path()));
    if mixed {
        return compress_mixed(paths, kind, &parent);
    }
    let base = if paths.len() == 1 {
        paths[0].file_name().unwrap().to_string_lossy().into_owned()
    } else {
        "Archive".into()
    };
    let ext = match kind {
        "tar" => ".tar",
        "tgz" => ".tar.gz",
        "7z" => ".7z",
        _ => ".zip",
    };
    let out = unique_dest(&parent, &format!("{base}{ext}"), false);
    let names: Vec<_> = paths.iter().filter_map(|p| p.file_name().map(|n| n.to_os_string())).collect();
    let res = match kind {
        "tar" if which("tar").is_some() => {
            run(Command::new("tar").arg("-cf").arg(&out).arg("-C").arg(&parent).arg("--").args(&names))
        }
        "tgz" if which("tar").is_some() => {
            run(Command::new("tar").arg("-czf").arg(&out).arg("-C").arg(&parent).arg("--").args(&names))
        }
        "7z" if which("7z").is_some() => {
            run(Command::new("7z").arg("a").arg("-bd").arg(&out).args(&names).current_dir(&parent))
        }
        "7z" => Err("install `7z` to create 7z archives".into()),
        "tar" | "tgz" => Err("install `tar` to create tar archives".into()),
        _ if which("zip").is_some() => {
            run(Command::new("zip").arg("-r").arg("-q").arg(&out).arg("--").args(&names).current_dir(&parent))
        }
        _ if which("bsdtar").is_some() => {
            run(Command::new("bsdtar").arg("-a").arg("-cf").arg(&out).arg("--").args(&names).current_dir(&parent))
        }
        _ => Err("install `zip` or `bsdtar` to create archives".into()),
    };
    res.map_err(|e| format!("Couldn't compress: {e}"))?;
    Ok(out)
}

/// Search results can come from several folders. Stage copies under unique names
/// so the archive gets every selected file, including two files that share a name.
fn compress_mixed(paths: &[PathBuf], kind: &str, parent: &Path) -> Result<PathBuf, String> {
    let stage = parent.join(format!(".kfiles-compress-{}", std::process::id()));
    let _ = fs::remove_dir_all(&stage);
    fs::create_dir(&stage).map_err(|e| e.to_string())?;
    let staged = (|| {
        let mut names = Vec::new();
        for path in paths {
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "item".into());
            let is_dir = fs::symlink_metadata(path).map(|m| m.is_dir()).unwrap_or(false);
            let dest = unique_dest(&stage, &name, is_dir);
            copy_recursive(path, &dest).map_err(|e| e.to_string())?;
            names.push(dest);
        }
        compress_as(&names, kind)
    })();
    let made = match staged {
        Ok(made) => made,
        Err(e) => {
            let _ = fs::remove_dir_all(&stage);
            return Err(e);
        }
    };
    // compress_as wrote the archive next to the staged copies. Move it out before the stage is removed.
    let name = made.file_name().ok_or("Couldn't compress")?.to_string_lossy().into_owned();
    let dest = unique_dest(parent, &name, false);
    let moved = fs::rename(&made, &dest).map_err(|e| e.to_string());
    let _ = fs::remove_dir_all(&stage);
    moved?;
    Ok(dest)
}

pub fn is_remote_uri(s: &str) -> bool {
    let s = s.trim().to_ascii_lowercase();
    ["smb://", "sftp://", "ftp://", "ftps://", "nfs://", "dav://", "davs://", "afp://"]
        .iter()
        .any(|p| s.starts_with(p))
}

/// Mount a network URI with GVfs and return the local folder, including any path inside the share.
pub fn mount_remote(uri: &str) -> Result<PathBuf, String> {
    let uri = uri.trim();
    if let Some(path) = resolve_remote(uri) {
        if path.is_dir() {
            return Ok(path);
        }
    }
    if which("gio").is_none() {
        return Err("Connecting to a server needs gio".into());
    }
    let out = Command::new("gio").args(["mount", uri]).output().map_err(|e| e.to_string())?;
    for _ in 0..20 {
        if let Some(path) = resolve_remote(uri) {
            if path.is_dir() {
                return Ok(path);
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let err = String::from_utf8_lossy(&out.stderr);
    let msg = err.lines().next().unwrap_or("").trim();
    if msg.is_empty() {
        Err(format!("Couldn't open {uri}"))
    } else {
        Err(msg.to_string())
    }
}

pub fn resolve_remote(uri: &str) -> Option<PathBuf> {
    let (scheme, host, user, share, rest) = split_remote(uri)?;
    let dir = gvfs_dir()?;
    let rd = fs::read_dir(dir).ok()?;
    for ent in rd.flatten() {
        let name = ent.file_name().to_string_lossy().into_owned();
        if gvfs_matches(&name, &scheme, &host, user.as_deref(), share.as_deref()) {
            let mut path = ent.path();
            for part in rest.split('/').filter(|s| !s.is_empty()) {
                path.push(percent_decode(part));
            }
            return Some(path);
        }
    }
    None
}

pub fn remote_uri_for(path: &Path) -> Option<String> {
    let dir = gvfs_dir()?;
    let rel = path.strip_prefix(&dir).ok()?;
    let mut parts = rel.iter();
    let mount = parts.next()?.to_string_lossy();
    let uri = uri_from_gvfs(&mount)?;
    let extra: Vec<String> = parts.map(|p| p.to_string_lossy().into_owned()).collect();
    if extra.is_empty() {
        Some(uri)
    } else {
        Some(format!("{}/{}", uri.trim_end_matches('/'), extra.join("/")))
    }
}

fn split_remote(uri: &str) -> Option<(String, String, Option<String>, Option<String>, String)> {
    let uri = uri.trim();
    let (scheme, rest) = uri.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    let rest = rest.trim_start_matches('/');
    let (auth, path) = rest.split_once('/').map(|(a, p)| (a, p.to_string())).unwrap_or((rest, String::new()));
    let (user, host) = match auth.rsplit_once('@') {
        Some((user, host)) => (Some(percent_decode(user.split(':').next().unwrap_or(user))), percent_decode(host)),
        None => (None, percent_decode(auth)),
    };
    if host.is_empty() {
        return None;
    }
    let mut segs = path.split('/').filter(|s| !s.is_empty());
    let share = if scheme == "smb" { segs.next().map(percent_decode) } else { None };
    let rest = segs.collect::<Vec<_>>().join("/");
    Some((scheme, host, user, share, rest))
}

fn gvfs_matches(name: &str, scheme: &str, host: &str, user: Option<&str>, share: Option<&str>) -> bool {
    let (kind, attrs) = name.split_once(':').unwrap_or((name, ""));
    let kind_ok = match scheme {
        "smb" => kind == "smb-share" || kind == "smb",
        other => kind == other,
    };
    if !kind_ok {
        return false;
    }
    let map: Vec<(&str, String)> = attrs
        .split(',')
        .filter_map(|kv| kv.split_once('=').map(|(k, v)| (k, percent_decode(v))))
        .collect();
    let get = |key: &str| map.iter().find(|(k, _)| *k == key).map(|(_, v)| v.as_str());
    let host_ok = get("server").or_else(|| get("host")).is_some_and(|h| h.eq_ignore_ascii_case(host));
    let share_ok = share.is_none_or(|s| get("share").is_some_and(|g| g.eq_ignore_ascii_case(s)));
    let user_ok = user.is_none_or(|u| get("user").is_none_or(|g| g == u));
    host_ok && share_ok && user_ok
}

fn uri_from_gvfs(name: &str) -> Option<String> {
    let (kind, attrs) = name.split_once(':')?;
    let map: Vec<(&str, String)> = attrs
        .split(',')
        .filter_map(|kv| kv.split_once('=').map(|(k, v)| (k, percent_decode(v))))
        .collect();
    let get = |key: &str| map.iter().find(|(k, _)| *k == key).map(|(_, v)| v.clone());
    let host = get("server").or_else(|| get("host"))?;
    let user = get("user");
    let auth = match user {
        Some(u) if !u.is_empty() => format!("{u}@{host}"),
        _ => host,
    };
    match kind {
        "smb-share" | "smb" => {
            let share = get("share").unwrap_or_default();
            Some(if share.is_empty() { format!("smb://{auth}") } else { format!("smb://{auth}/{share}") })
        }
        "sftp" | "ftp" | "ftps" | "dav" | "davs" | "nfs" | "afp" => Some(format!("{kind}://{auth}")),
        _ => None,
    }
}

/// Files-style extract: one top-level item lands in the current folder, several items get a new folder.
pub fn extract_smart(archive: &Path) -> Result<PathBuf, String> {
    let parent = archive.parent().ok_or("no parent folder")?;
    let tops = archive_top_level(archive);
    if tops.len() == 1 {
        let name = &tops[0];
        let dest = parent.join(name);
        if fs::symlink_metadata(&dest).is_ok() {
            return extract(archive);
        }
        extract_into(archive, parent)?;
        if fs::symlink_metadata(&dest).is_ok() {
            return Ok(dest);
        }
    }
    extract(archive)
}

fn extract_into(archive: &Path, dest: &Path) -> Result<(), String> {
    let fname = archive.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let res = if which("bsdtar").is_some() {
        run(Command::new("bsdtar").arg("-xf").arg(archive).arg("-C").arg(dest))
    } else if fname.to_lowercase().ends_with(".zip") && which("unzip").is_some() {
        run(Command::new("unzip").arg("-q").arg(archive).arg("-d").arg(dest))
    } else if which("7z").is_some() {
        run(Command::new("7z").arg("x").arg(format!("-o{}", dest.display())).arg(archive))
    } else {
        run(Command::new("tar").arg("-xf").arg(archive).arg("-C").arg(dest))
    };
    res.map_err(|e| format!("Couldn't extract: {e}"))
}

fn archive_top_level(archive: &Path) -> Vec<String> {
    let listing = if which("bsdtar").is_some() {
        Command::new("bsdtar").arg("-tf").arg(archive).output()
    } else if which("unzip").is_some() {
        Command::new("unzip").arg("-Z1").arg(archive).output()
    } else if which("7z").is_some() {
        Command::new("7z").args(["l", "-ba", "-slt"]).arg(archive).output()
    } else {
        Command::new("tar").arg("-tf").arg(archive).output()
    };
    let Ok(out) = listing else { return Vec::new() };
    if !out.status.success() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut tops = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        let path = line.strip_prefix("Path = ").unwrap_or(line);
        if path.is_empty() || path == "." {
            continue;
        }
        let top = path.trim_start_matches("./").split('/').next().unwrap_or("");
        if !top.is_empty() && !tops.iter().any(|t| t == top) {
            tops.push(top.to_string());
        }
    }
    tops
}

#[derive(Clone, Debug)]
pub struct ArchiveMember {
    pub rel: PathBuf,
    pub is_dir: bool,
    pub size: u64,
}

fn cache_home() -> PathBuf {
    std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from).unwrap_or_else(|| home_dir().join(".cache"))
}

fn safe_member(rel: &str) -> Option<PathBuf> {
    let rel = rel.trim().trim_start_matches("./").trim_end_matches('/');
    if rel.is_empty() || rel == "." {
        return None;
    }
    let p = PathBuf::from(rel);
    if p.is_absolute() || p.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
        return None;
    }
    Some(p)
}

fn parse_7z_slt(text: &str) -> Vec<ArchiveMember> {
    let mut out = Vec::new();
    let mut path = None;
    let mut size = 0u64;
    let mut is_dir = false;
    let flush = |path: &mut Option<String>, size: &mut u64, is_dir: &mut bool, out: &mut Vec<ArchiveMember>| {
        if let Some(p) = path.take() {
            if let Some(rel) = safe_member(&p) {
                out.push(ArchiveMember { rel, is_dir: *is_dir, size: *size });
            }
        }
        *size = 0;
        *is_dir = false;
    };
    for line in text.lines() {
        if line.is_empty() {
            flush(&mut path, &mut size, &mut is_dir, &mut out);
            continue;
        }
        if let Some(v) = line.strip_prefix("Path = ") {
            flush(&mut path, &mut size, &mut is_dir, &mut out);
            path = Some(v.to_string());
        } else if let Some(v) = line.strip_prefix("Size = ") {
            size = v.parse().unwrap_or(0);
        } else if let Some(v) = line.strip_prefix("Folder = ") {
            is_dir = v.trim() == "+";
        } else if line.starts_with("Attributes = ") && line.contains('D') {
            is_dir = true;
        }
    }
    flush(&mut path, &mut size, &mut is_dir, &mut out);
    out
}

fn parse_tar_tv(text: &str) -> Vec<ArchiveMember> {
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let is_dir = line.starts_with('d') || line.ends_with('/');
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() < 6 {
            continue;
        }
        // bsdtar -tv: mode links user group size date time name...
        let size = parts.get(4).and_then(|s| s.parse().ok()).unwrap_or(0);
        let name = if parts.len() >= 9 {
            parts[8..].join(" ")
        } else {
            parts.last().unwrap().to_string()
        };
        if let Some(rel) = safe_member(&name) {
            out.push(ArchiveMember { rel, is_dir, size });
        }
    }
    out
}

fn parse_plain_list(text: &str) -> Vec<ArchiveMember> {
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with("Path = ") {
            continue;
        }
        let is_dir = line.ends_with('/');
        if let Some(rel) = safe_member(line) {
            out.push(ArchiveMember { rel, is_dir, size: 0 });
        }
    }
    out
}

pub fn list_archive_members(archive: &Path) -> Result<Vec<ArchiveMember>, String> {
    if which("7z").is_some() {
        let out = Command::new("7z").args(["l", "-ba", "-slt"]).arg(archive).output().map_err(|e| e.to_string())?;
        if out.status.success() {
            let members = parse_7z_slt(&String::from_utf8_lossy(&out.stdout));
            if !members.is_empty() {
                return Ok(members);
            }
        }
    }
    if which("bsdtar").is_some() {
        let out = Command::new("bsdtar").arg("-tvf").arg(archive).output().map_err(|e| e.to_string())?;
        if out.status.success() {
            let members = parse_tar_tv(&String::from_utf8_lossy(&out.stdout));
            if !members.is_empty() {
                return Ok(members);
            }
        }
    }
    if which("unzip").is_some() {
        let out = Command::new("unzip").arg("-Z1").arg(archive).output().map_err(|e| e.to_string())?;
        if out.status.success() {
            let members = parse_plain_list(&String::from_utf8_lossy(&out.stdout));
            if !members.is_empty() {
                return Ok(members);
            }
        }
    }
    if which("tar").is_some() {
        let out = Command::new("tar").arg("-tvf").arg(archive).output().map_err(|e| e.to_string())?;
        if out.status.success() {
            return Ok(parse_tar_tv(&String::from_utf8_lossy(&out.stdout)));
        }
    }
    Err("Couldn't list this archive. Install 7z, bsdtar, unzip or tar.".into())
}

fn with_implied_dirs(members: Vec<ArchiveMember>) -> Vec<ArchiveMember> {
    let mut seen = HashMap::new();
    for m in members {
        seen.insert(m.rel.clone(), m);
    }
    let keys: Vec<PathBuf> = seen.keys().cloned().collect();
    for rel in keys {
        let mut parent = rel.parent().map(Path::to_path_buf);
        while let Some(p) = parent {
            if p.as_os_str().is_empty() {
                break;
            }
            seen.entry(p.clone()).or_insert(ArchiveMember { rel: p.clone(), is_dir: true, size: 0 });
            parent = p.parent().map(Path::to_path_buf);
        }
    }
    seen.into_values().collect()
}

fn archive_child_entry(archive: &Path, rel: &Path, is_dir: bool, size: u64) -> Entry {
    let path = archive.join(rel);
    let name = clean_name(&rel.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
    let kind = if is_dir {
        "Folder".to_string()
    } else {
        match rel.extension().and_then(|e| e.to_str()) {
            Some(ext) if !ext.is_empty() => format!("{} file", ext.to_uppercase()),
            _ => "File".to_string(),
        }
    };
    Entry {
        lname: name.to_lowercase(),
        hidden: name.starts_with('.'),
        icon: resolve_icon(&path, is_dir),
        tags: Vec::new(),
        rating: 0,
        comment: SharedString::default(),
        size_text: if is_dir { SharedString::default() } else { format_size(size).into() },
        date_text: SharedString::default(),
        subtitle: SharedString::default(),
        origin: SharedString::default(),
        deleted: None,
        name: name.into(),
        path,
        is_dir,
        is_symlink: false,
        size,
        modified: None,
        created: None,
        accessed: None,
        kind: kind.into(),
        is_image: !is_dir && is_image_ext(rel),
        thumb_kind: None,
        thumb: None,
        folder_previews: Vec::new(),
    }
}

/// Lists one folder inside an archive. `inner` is empty at the archive root.
pub fn list_archive(archive: &Path, inner: &Path, show_hidden: bool) -> Result<Vec<Entry>, String> {
    let members = with_implied_dirs(list_archive_members(archive)?);
    let mut out = Vec::new();
    for m in members {
        let parent = m.rel.parent().unwrap_or(Path::new(""));
        if parent != inner {
            continue;
        }
        let e = archive_child_entry(archive, &m.rel, m.is_dir, m.size);
        if show_hidden || !e.hidden {
            out.push(e);
        }
    }
    Ok(out)
}

pub fn split_archive_member(path: &Path) -> Option<(PathBuf, PathBuf)> {
    let mut cur = path;
    while let Some(parent) = cur.parent() {
        if parent.is_file() && is_archive(parent) {
            let member = path.strip_prefix(parent).ok()?.to_path_buf();
            if member.as_os_str().is_empty() {
                return None;
            }
            return Some((parent.to_path_buf(), member));
        }
        cur = parent;
    }
    None
}

pub fn archive_writable(path: &Path) -> bool {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("").to_ascii_lowercase();
    [".zip", ".7z", ".tar", ".tar.gz", ".tgz", ".tar.bz2", ".tbz", ".tbz2", ".tar.xz", ".txz"]
        .iter()
        .any(|ext| name.ends_with(ext))
}

/// Copies `items` into `inner` inside `archive` and rewrites the archive.
pub fn add_to_archive(archive: &Path, inner: &Path, items: &[PathBuf]) -> Result<(), String> {
    if !archive_writable(archive) {
        return Err("This archive can't be changed. Extract it first.".into());
    }
    let parent = archive.parent().ok_or("The archive has no folder.")?;
    let stage = parent.join(format!(".kfiles-archive-{}", std::process::id()));
    let packed = parent.join(format!(".kfiles-archive-out-{}", std::process::id()));
    let _ = fs::remove_dir_all(&stage);
    let _ = fs::remove_file(&packed);
    fs::create_dir(&stage).map_err(|e| e.to_string())?;
    let result = (|| {
        extract_into(archive, &stage)?;
        let dest_dir = if inner.as_os_str().is_empty() { stage.clone() } else { stage.join(inner) };
        fs::create_dir_all(&dest_dir).map_err(|e| e.to_string())?;
        for src in items {
            if src == archive || archive.starts_with(src) {
                return Err("Can't add an archive to itself.".into());
            }
            let name = src.file_name().map(|n| n.to_string_lossy().into_owned()).ok_or("An item has no name.")?;
            let is_dir = fs::symlink_metadata(src).map(|m| m.is_dir()).unwrap_or(false);
            let dest = unique_dest(&dest_dir, &name, is_dir);
            copy_into_stage(src, &dest)?;
        }
        pack_stage(&stage, &packed, archive)?;
        fs::rename(&packed, archive).map_err(|e| format!("Couldn't replace the archive: {e}"))?;
        Ok(())
    })();
    let _ = fs::remove_dir_all(&stage);
    let _ = fs::remove_file(&packed);
    result
}

/// Drop or paste into an archive. Copies the files and leaves the originals in place.
pub fn drop_into_archive(archive: &Path, inner: &Path, items: &[PathBuf]) -> Result<(), String> {
    add_to_archive(archive, inner, items)
}

fn copy_into_stage(src: &Path, dest: &Path) -> Result<(), String> {
    let meta = fs::symlink_metadata(src).map_err(|e| e.to_string())?;
    if meta.file_type().is_symlink() {
        let target = fs::read_link(src).map_err(|e| e.to_string())?;
        std::os::unix::fs::symlink(target, dest).map_err(|e| e.to_string())?;
        return Ok(());
    }
    if meta.is_dir() {
        fs::create_dir_all(dest).map_err(|e| e.to_string())?;
        for entry in fs::read_dir(src).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            copy_into_stage(&entry.path(), &dest.join(entry.file_name()))?;
        }
        return Ok(());
    }
    if !meta.is_file() {
        return Err(format!("Can't add \"{}\" to an archive", src.display()));
    }
    fs::copy(src, dest).map(|_| ()).map_err(|e| e.to_string())
}

fn pack_stage(stage: &Path, out: &Path, original: &Path) -> Result<(), String> {
    let mut names = Vec::new();
    for entry in fs::read_dir(stage).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        names.push(entry.file_name());
    }
    if names.is_empty() {
        return Err("The archive would be empty.".into());
    }
    let name = original.file_name().and_then(|n| n.to_str()).unwrap_or("").to_ascii_lowercase();
    let res = if name.ends_with(".7z") {
        if which("7z").is_none() {
            return Err("Install 7z to change this archive.".into());
        }
        run(Command::new("7z").arg("a").arg("-bd").arg(out).args(&names).current_dir(stage))
    } else if name.ends_with(".tar") || name.ends_with(".tar.gz") || name.ends_with(".tgz") || name.ends_with(".tar.bz2") || name.ends_with(".tbz") || name.ends_with(".tbz2") || name.ends_with(".tar.xz") || name.ends_with(".txz") {
        if which("tar").is_none() {
            return Err("Install tar to change this archive.".into());
        }
        let flag = if name.ends_with(".tar.gz") || name.ends_with(".tgz") {
            "-czf"
        } else if name.ends_with(".tar.bz2") || name.ends_with(".tbz") || name.ends_with(".tbz2") {
            "-cjf"
        } else if name.ends_with(".tar.xz") || name.ends_with(".txz") {
            "-cJf"
        } else {
            "-cf"
        };
        run(Command::new("tar").arg(flag).arg(out).arg("-C").arg(stage).arg("--").args(&names))
    } else if which("zip").is_some() {
        run(Command::new("zip").arg("-r").arg("-q").arg(out).arg("--").args(&names).current_dir(stage))
    } else if which("bsdtar").is_some() {
        run(Command::new("bsdtar").arg("-a").arg("-cf").arg(out).arg("-C").arg(stage).arg("--").args(&names))
    } else {
        return Err("Install zip or bsdtar to change this archive.".into());
    };
    res.map_err(|e| format!("Couldn't update the archive: {e}"))
}

pub fn extract_archive_members(archive: &Path, members: &[PathBuf], dest: &Path) -> Result<Vec<PathBuf>, String> {
    fs::create_dir_all(dest).map_err(|e| e.to_string())?;
    if members.is_empty() {
        extract_into(archive, dest)?;
        return Ok(Vec::new());
    }
    // Extract beside the destination, then move into place under a free name.
    // Writing straight into dest let unzip -o and bsdtar replace existing files.
    let stage = dest.join(format!(".kfiles-extract-{}", std::process::id()));
    let _ = fs::remove_dir_all(&stage);
    fs::create_dir(&stage).map_err(|e| e.to_string())?;
    let extracted = extract_members_into(archive, members, &stage);
    if let Err(e) = extracted {
        let _ = fs::remove_dir_all(&stage);
        return Err(e);
    }
    let mut placed = Vec::new();
    let moved = (|| {
        let rd = fs::read_dir(&stage).map_err(|e| e.to_string())?;
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
            let target = unique_dest(dest, &name, is_dir);
            fs::rename(entry.path(), &target).map_err(|e| e.to_string())?;
            placed.push(target);
        }
        Ok::<_, String>(())
    })();
    let _ = fs::remove_dir_all(&stage);
    moved?;
    Ok(placed)
}

fn extract_members_into(archive: &Path, members: &[PathBuf], dest: &Path) -> Result<(), String> {
    let names: Vec<String> = members.iter().map(|m| m.to_string_lossy().into_owned()).collect();
    if which("bsdtar").is_some() {
        let mut cmd = Command::new("bsdtar");
        cmd.arg("-xf").arg(archive).arg("-C").arg(dest).arg("--");
        for n in &names {
            cmd.arg(n);
        }
        if run(&mut cmd).is_ok() {
            return Ok(());
        }
    }
    if which("7z").is_some() {
        let mut cmd = Command::new("7z");
        cmd.arg("x").arg("-y").arg(format!("-o{}", dest.display())).arg(archive);
        for n in &names {
            cmd.arg(n);
        }
        if run(&mut cmd).is_ok() {
            return Ok(());
        }
    }
    if which("unzip").is_some() {
        let mut cmd = Command::new("unzip");
        cmd.arg("-q").arg("-o").arg(archive).args(&names).arg("-d").arg(dest);
        if run(&mut cmd).is_ok() {
            return Ok(());
        }
    }
    Err("Couldn't extract from this archive".into())
}

pub fn extract_archive_file(archive: &Path, member: &Path) -> Result<PathBuf, String> {
    let key = format!("{:x}", md5::compute(format!("{}:{}", archive.display(), member.display()).as_bytes()));
    let dir = cache_dir().join("archive-open").join(key);
    let _ = fs::remove_dir_all(&dir);
    extract_archive_members(archive, &[member.to_path_buf()], &dir)?;
    let out = dir.join(member);
    if out.exists() {
        Ok(out)
    } else if let Some(name) = member.file_name() {
        let flat = dir.join(name);
        if flat.exists() { Ok(flat) } else { Err("Extracted file is missing".into()) }
    } else {
        Err("Extracted file is missing".into())
    }
}

pub struct RichPreview {
    pub image: Option<PathBuf>,
    pub text: Option<String>,
    pub rows: Vec<(String, String)>,
}

fn preview_cache_png(path: &Path, tag: &str) -> PathBuf {
    let dir = cache_dir().join("preview");
    let _ = fs::create_dir_all(&dir);
    let key = format!("{:x}", md5::compute(format!("{}:{tag}", path.display()).as_bytes()));
    dir.join(format!("{key}.png"))
}

fn run_ok(cmd: &mut Command) -> bool {
    cmd.output().map(|o| o.status.success()).unwrap_or(false)
}

fn cmd_stdout(cmd: &mut Command) -> Option<String> {
    let out = cmd.output().ok()?;
    if out.status.success() {
        Some(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        None
    }
}

fn strip_xml(xml: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for c in xml.chars() {
        match c {
            '<' => in_tag = true,
            '>' => {
                in_tag = false;
                out.push(' ');
            }
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn office_text(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?.to_ascii_lowercase();
    let inner = if name.ends_with(".docx") {
        "word/document.xml"
    } else if name.ends_with(".xlsx") {
        "xl/sharedStrings.xml"
    } else if name.ends_with(".pptx") {
        "ppt/slides/slide1.xml"
    } else if name.ends_with(".odt") || name.ends_with(".ods") || name.ends_with(".odp") {
        "content.xml"
    } else if name.ends_with(".epub") {
        return epub_text(path);
    } else {
        return None;
    };
    let xml = if which("unzip").is_some() {
        cmd_stdout(Command::new("unzip").args(["-p"]).arg(path).arg(inner))?
    } else if which("bsdtar").is_some() {
        cmd_stdout(Command::new("bsdtar").args(["-xOf"]).arg(path).arg(inner))?
    } else {
        return None;
    };
    let text = strip_xml(&xml);
    if text.is_empty() { None } else { Some(text.chars().take(4000).collect()) }
}

fn epub_text(path: &Path) -> Option<String> {
    let listing = cmd_stdout(Command::new("unzip").args(["-Z1"]).arg(path))?;
    let page = listing.lines().find(|l| {
        let l = l.to_ascii_lowercase();
        l.ends_with(".xhtml") || l.ends_with(".html") || l.ends_with(".htm")
    })?;
    let html = cmd_stdout(Command::new("unzip").args(["-p"]).arg(path).arg(page))?;
    let text = strip_xml(&html);
    if text.is_empty() { None } else { Some(text.chars().take(4000).collect()) }
}

fn read_text_head(path: &Path, max: usize) -> Option<String> {
    let mut buf = vec![0u8; max];
    let n = fs::File::open(path).ok()?.read(&mut buf).ok()?;
    buf.truncate(n);
    if buf.contains(&0) {
        return None;
    }
    Some(String::from_utf8_lossy(&buf).into_owned())
}

fn hex_preview(path: &Path) -> Option<String> {
    let mut buf = vec![0u8; 256];
    let n = fs::File::open(path).ok()?.read(&mut buf).ok()?;
    buf.truncate(n);
    if buf.is_empty() {
        return Some("(empty file)".into());
    }
    let mut lines = Vec::new();
    for (i, chunk) in buf.chunks(16).enumerate() {
        let hex: Vec<String> = chunk.iter().map(|b| format!("{b:02x}")).collect();
        let ascii: String = chunk.iter().map(|b| if b.is_ascii_graphic() || *b == b' ' { *b as char } else { '.' }).collect();
        lines.push(format!("{:04x}  {:<48}  {ascii}", i * 16, hex.join(" ")));
    }
    Some(lines.join("\n"))
}

fn ffprobe_rows(path: &Path) -> Vec<(String, String)> {
    let mut rows = Vec::new();
    if which("ffprobe").is_none() {
        return rows;
    }
    if let Some(out) = cmd_stdout(
        Command::new("ffprobe")
            .args(["-v", "error", "-show_entries", "format=duration,bit_rate:stream=codec_type,codec_name,width,height,sample_rate,channels", "-of", "default=nw=1"])
            .arg(path),
    ) {
        for line in out.lines() {
            if let Some((k, v)) = line.split_once('=') {
                if v.is_empty() || v == "N/A" {
                    continue;
                }
                let label = match k {
                    "duration" => "Duration",
                    "bit_rate" => "Bit rate",
                    "codec_name" => "Codec",
                    "width" => "Width",
                    "height" => "Height",
                    "sample_rate" => "Sample rate",
                    "channels" => "Channels",
                    "codec_type" => continue,
                    _ => k,
                };
                let value = if k == "duration" {
                    v.parse::<f64>().ok().map(|s| format!("{:.0}s", s)).unwrap_or_else(|| v.to_string())
                } else {
                    v.to_string()
                };
                if !rows.iter().any(|(a, _)| a == label) {
                    rows.push((label.to_string(), value));
                }
            }
        }
    }
    rows
}

fn pdf_rows(path: &Path) -> Vec<(String, String)> {
    let mut rows = Vec::new();
    if which("pdfinfo").is_none() {
        return rows;
    }
    if let Some(out) = cmd_stdout(Command::new("pdfinfo").arg(path)) {
        for line in out.lines() {
            if let Some((k, v)) = line.split_once(':') {
                let k = k.trim();
                if matches!(k, "Pages" | "Title" | "Author" | "Page size" | "PDF version") {
                    rows.push((k.to_string(), v.trim().to_string()));
                }
            }
        }
    }
    rows
}

fn render_pdf_preview(path: &Path) -> Option<PathBuf> {
    let modified = fs::metadata(path).ok().and_then(|m| m.modified().ok());
    if which("pdftoppm").is_none() {
        return cached_thumbnail(path, modified).map(|p| p.to_path_buf());
    }
    let out = preview_cache_png(path, "pdf");
    if out.is_file() && preview_fresh(&out, modified) {
        return Some(out);
    }
    let prefix = out.with_extension("pdfraw");
    let ok = run_ok(
        Command::new("pdftoppm")
            .args(["-png", "-f", "1", "-l", "1", "-singlefile", "-scale-to", "800"])
            .arg(path)
            .arg(&prefix),
    );
    let raw = prefix.with_extension("pdfraw.png");
    if ok && raw.is_file() {
        let _ = fs::rename(&raw, &out);
        Some(out)
    } else {
        let _ = fs::remove_file(&raw);
        None
    }
}

fn render_video_preview(path: &Path) -> Option<PathBuf> {
    let modified = fs::metadata(path).ok().and_then(|m| m.modified().ok());
    if let Some(t) = cached_thumbnail(path, modified) {
        return Some(t.to_path_buf());
    }
    if which("ffmpeg").is_none() {
        return None;
    }
    let out = preview_cache_png(path, "video");
    if out.is_file() && preview_fresh(&out, modified) {
        return Some(out);
    }
    let grab = |seek: &str| {
        let _ = fs::remove_file(&out);
        run_ok(
            Command::new("ffmpeg")
                .args(["-y", "-v", "error", "-ss", seek, "-i"])
                .arg(path)
                .args(["-frames:v", "1", "-vf", "scale=640:-2"])
                .arg(&out),
        ) && out.is_file()
    };
    (grab("3") || grab("0")).then_some(out)
}

/// Builds a preview for as many file types as the local tools allow.
pub fn rich_preview(path: &Path, archive_member: bool) -> RichPreview {
    let mut preview = RichPreview { image: None, text: None, rows: Vec::new() };
    let real = if archive_member {
        split_archive_member(path).and_then(|(archive, member)| extract_archive_file(&archive, &member).ok())
    } else {
        Some(path.to_path_buf())
    };
    let Some(real) = real else { return preview };
    if real.is_dir() {
        return preview;
    }
    let ext = real.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    if let Some(m) = mime_guess::from_path(&real).first() {
        preview.rows.push(("MIME".into(), m.essence_str().to_string()));
    }
    if is_image_ext(&real) || matches!(ext.as_str(), "svg" | "jxl" | "heic" | "heif" | "avif") {
        preview.image = Some(real.clone());
        return preview;
    }
    if ext == "pdf" {
        preview.image = render_pdf_preview(&real);
        preview.rows.extend(pdf_rows(&real));
        preview.text = cmd_stdout(Command::new("pdftotext").args(["-f", "1", "-l", "2", "-q"]).arg(&real).arg("-"))
            .map(|t| t.lines().take(40).collect::<Vec<_>>().join("\n"))
            .filter(|t| !t.trim().is_empty());
        return preview;
    }
    if thumb_kind(&real) == Some(ThumbKind::Video) {
        preview.image = render_video_preview(&real);
        preview.rows.extend(ffprobe_rows(&real));
        return preview;
    }
    if matches!(ext.as_str(), "mp3" | "flac" | "ogg" | "oga" | "opus" | "wav" | "aac" | "m4a" | "wma" | "aiff") {
        preview.rows.extend(ffprobe_rows(&real));
        if which("mediainfo").is_some() {
            preview.text = cmd_stdout(Command::new("mediainfo").arg(&real)).map(|t| t.lines().take(30).collect::<Vec<_>>().join("\n"));
        }
        return preview;
    }
    if is_archive(&real) {
        if let Ok(members) = list_archive_members(&real) {
            preview.rows.push(("Items".into(), members.len().to_string()));
            let listing = members
                .iter()
                .take(40)
                .map(|m| format!("{}{}", m.rel.display(), if m.is_dir { "/" } else { "" }))
                .collect::<Vec<_>>()
                .join("\n");
            preview.text = Some(listing);
        }
        return preview;
    }
    if let Some(text) = office_text(&real) {
        preview.text = Some(text);
        return preview;
    }
    if let Some(text) = read_text_head(&real, 16 * 1024) {
        preview.text = Some(text.lines().take(80).collect::<Vec<_>>().join("\n"));
        return preview;
    }
    preview.text = hex_preview(&real);
    preview
}

fn hash_cmd(bin: &str, path: &Path) -> Option<String> {
    let out = Command::new(bin).arg("--").arg(path).output().ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8_lossy(&out.stdout).split_whitespace().next().map(|s| s.to_string())
}

pub fn path_to_file_uri(path: &Path) -> String {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/")).join(path)
    };
    let mut out = String::from("file://");
    for &b in abs.to_string_lossy().as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

pub fn file_uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.trim().strip_prefix("file://")?;
    let path = rest.strip_prefix("localhost").unwrap_or(rest);
    if path.is_empty() {
        return None;
    }
    Some(PathBuf::from(percent_decode(path)))
}

/// Put files on the system clipboard so Dolphin and other apps can paste them.
pub fn set_file_clipboard(paths: &[PathBuf], cut: bool) {
    if paths.is_empty() {
        return;
    }
    let uris: Vec<String> = paths.iter().map(|p| path_to_file_uri(p)).collect();
    let uri_list = format!("{}\r\n", uris.join("\r\n"));
    let gnome = format!("{}\n{}", if cut { "cut" } else { "copy" }, uris.join("\n"));
    let plain = paths.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join("\n");
    let parts = [
        ("text/uri-list", uri_list.as_bytes()),
        ("x-special/gnome-copied-files", gnome.as_bytes()),
        ("text/plain", plain.as_bytes()),
    ];
    if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        let _ = write_wayland_clipboard(&parts);
        return;
    }
    let _ = write_x11_clipboard(&parts);
}

/// Files currently on the system clipboard, and whether they were cut.
pub fn get_file_clipboard() -> Option<(Vec<PathBuf>, bool)> {
    if let Some(raw) = read_clipboard_mime("x-special/gnome-copied-files") {
        let text = String::from_utf8_lossy(&raw);
        let mut lines = text.lines();
        let cut = matches!(lines.next().map(str::trim), Some("cut"));
        let paths: Vec<PathBuf> = lines.filter_map(file_uri_to_path).filter(|p| path_present(p)).collect();
        if !paths.is_empty() {
            return Some((paths, cut));
        }
    }
    let raw = read_clipboard_mime("text/uri-list")?;
    let text = String::from_utf8_lossy(&raw);
    let paths: Vec<PathBuf> = text
        .lines()
        .filter(|l| !l.starts_with('#'))
        .filter_map(file_uri_to_path)
        .filter(|p| path_present(p))
        .collect();
    (!paths.is_empty()).then_some((paths, false))
}

fn write_clipboard_mime(mime: &str, bytes: &[u8]) -> bool {
    if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        return write_wayland_clipboard(&[(mime, bytes)]);
    }
    write_xclip(mime, bytes)
}

fn write_wayland_clipboard(parts: &[(&str, &[u8])]) -> bool {
    use wl_clipboard_rs::copy::{MimeSource, MimeType, Options, Source};
    let sources = parts
        .iter()
        .map(|(mime, bytes)| MimeSource {
            source: Source::Bytes((*bytes).to_vec().into_boxed_slice()),
            mime_type: MimeType::Specific((*mime).to_string()),
        })
        .collect();
    Options::new().copy_multi(sources).is_ok()
}

fn write_x11_clipboard(parts: &[(&str, &[u8])]) -> bool {
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{ConnectionExt, CreateWindowAux, EventMask, PropMode, SelectionNotifyEvent, WindowClass};
    use x11rb::protocol::Event;
    use x11rb::wrapper::ConnectionExt as _;
    use x11rb::COPY_DEPTH_FROM_PARENT;

    static OWNER: Mutex<Option<std::thread::JoinHandle<()>>> = Mutex::new(None);
    static PAYLOAD: Mutex<Vec<(String, Vec<u8>)>> = Mutex::new(Vec::new());
    static STARTED: AtomicBool = AtomicBool::new(false);

    {
        let mut payload = PAYLOAD.lock().unwrap_or_else(|e| e.into_inner());
        *payload = parts.iter().map(|(mime, bytes)| ((*mime).to_string(), (*bytes).to_vec())).collect();
    }
    if STARTED.swap(true, AtomicOrdering::SeqCst) {
        return true;
    }

    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let handle = std::thread::spawn(move || {
        let Ok((conn, screen_num)) = x11rb::connect(None) else {
            let _ = ready_tx.send(false);
            return;
        };
        let screen = &conn.setup().roots[screen_num];
        let win = match conn.generate_id() {
            Ok(id) => id,
            Err(_) => {
                let _ = ready_tx.send(false);
                return;
            }
        };
        let clipboard = conn.intern_atom(false, b"CLIPBOARD").ok().and_then(|c| c.reply().ok()).map(|r| r.atom);
        let targets = conn.intern_atom(false, b"TARGETS").ok().and_then(|c| c.reply().ok()).map(|r| r.atom);
        let atom_pair = conn.intern_atom(false, b"ATOM").ok().and_then(|c| c.reply().ok()).map(|r| r.atom);
        let (Some(clipboard), Some(targets), Some(atom_pair)) = (clipboard, targets, atom_pair) else {
            let _ = ready_tx.send(false);
            return;
        };
        if conn.create_window(
            COPY_DEPTH_FROM_PARENT,
            win,
            screen.root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_OUTPUT,
            0,
            &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
        ).is_err() {
            let _ = ready_tx.send(false);
            return;
        }
        if conn.set_selection_owner(win, clipboard, x11rb::CURRENT_TIME).is_err() || conn.flush().is_err() {
            let _ = ready_tx.send(false);
            return;
        }
        let _ = ready_tx.send(true);
        loop {
            let Ok(event) = conn.wait_for_event() else { break };
            match event {
                Event::SelectionClear(_) => break,
                Event::SelectionRequest(req) => {
                    let payload = PAYLOAD.lock().unwrap_or_else(|e| e.into_inner()).clone();
                    let mut property = req.property;
                    if property == x11rb::NONE {
                        property = req.target;
                    }
                    let mut success = false;
                    if req.target == targets {
                        let mut atoms = vec![targets];
                        for (mime, _) in &payload {
                            if let Ok(cookie) = conn.intern_atom(false, mime.as_bytes()) {
                                if let Ok(reply) = cookie.reply() {
                                    atoms.push(reply.atom);
                                }
                            }
                        }
                        success = conn.change_property32(PropMode::REPLACE, req.requestor, property, atom_pair, &atoms).is_ok();
                    } else if let Some((_, bytes)) = payload.iter().find(|(mime, _)| {
                        conn.intern_atom(false, mime.as_bytes()).ok().and_then(|c| c.reply().ok()).map(|r| r.atom) == Some(req.target)
                    }) {
                        success = conn.change_property8(PropMode::REPLACE, req.requestor, property, req.target, bytes).is_ok();
                    }
                    let notify = SelectionNotifyEvent {
                        response_type: x11rb::protocol::xproto::SELECTION_NOTIFY_EVENT,
                        sequence: 0,
                        time: req.time,
                        requestor: req.requestor,
                        selection: req.selection,
                        target: req.target,
                        property: if success { property } else { x11rb::NONE },
                    };
                    let _ = conn.send_event(false, req.requestor, EventMask::NO_EVENT, notify);
                    let _ = conn.flush();
                }
                _ => {}
            }
        }
        STARTED.store(false, AtomicOrdering::SeqCst);
    });
    if let Ok(mut owner) = OWNER.lock() {
        *owner = Some(handle);
    }
    let ok = ready_rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap_or(false);
    if !ok {
        STARTED.store(false, AtomicOrdering::SeqCst);
        return write_clipboard_mime("text/uri-list", parts.first().map(|(_, b)| *b).unwrap_or(&[]));
    }
    true
}

fn write_xclip(mime: &str, bytes: &[u8]) -> bool {
    use std::io::Write;
    use std::process::Stdio;
    if which("xclip").is_none() {
        return false;
    }
    let Ok(mut child) = Command::new("xclip")
        .args(["-selection", "clipboard", "-t", mime])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    if let Some(mut stdin) = child.stdin.take() {
        if stdin.write_all(bytes).is_err() {
            return false;
        }
    }
    child.wait().map(|s| s.success()).unwrap_or(false)
}

fn read_clipboard_mime(mime: &str) -> Option<Vec<u8>> {
    if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        use std::io::Read;
        let (mut pipe, _) = wl_clipboard_rs::paste::get_contents(
            wl_clipboard_rs::paste::ClipboardType::Regular,
            wl_clipboard_rs::paste::Seat::Unspecified,
            wl_clipboard_rs::paste::MimeType::Specific(mime),
        )
        .ok()?;
        let mut buf = Vec::new();
        pipe.read_to_end(&mut buf).ok()?;
        return Some(buf);
    }
    if which("xclip").is_none() {
        return None;
    }
    let out = Command::new("xclip").args(["-selection", "clipboard", "-t", mime, "-o"]).output().ok()?;
    out.status.success().then_some(out.stdout)
}

pub fn startup_paths(args: impl IntoIterator<Item = std::ffi::OsString>) -> Vec<PathBuf> {
    let cwd = std::env::current_dir().unwrap_or_else(|_| home_dir());
    args.into_iter()
        .filter_map(|a| {
            let raw = a.to_string_lossy();
            if raw.starts_with('-') {
                return None;
            }
            if let Some(p) = file_uri_to_path(&raw) {
                return path_present(&p).then_some(p);
            }
            let p = PathBuf::from(a);
            let p = if p.is_absolute() { p } else { cwd.join(p) };
            path_present(&p).then_some(p)
        })
        .collect()
}


// ----------------------------------------------------------------------------------------------
// "Open With" (freedesktop desktop entries + mime associations)
// ----------------------------------------------------------------------------------------------

#[derive(Clone)]
pub struct AppInfo {
    pub id: String,
    pub name: String,
    pub exec: String,
    pub icon: Option<String>,
}

fn data_dirs() -> Vec<PathBuf> {
    let mut v = vec![std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).unwrap_or_else(|| home_dir().join(".local/share"))];
    let dirs = std::env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".into());
    v.extend(dirs.split(':').filter(|s| !s.is_empty()).map(PathBuf::from));
    v
}

fn guessed_mime(path: &Path) -> String {
    if path.is_dir() {
        return "inode/directory".into();
    }
    mime_guess::from_path(path).first_raw().unwrap_or("application/octet-stream").to_string()
}

/// MIME type the desktop uses to open this file. `mime_guess` often disagrees
/// (`video/x-matroska` vs `video/matroska`), and a default saved under the wrong
/// name never takes effect.
fn mime_for(path: &Path) -> String {
    if path.is_dir() {
        return "inode/directory".into();
    }
    if has_tool("xdg-mime") {
        if let Ok(out) = Command::new("xdg-mime").args(["query", "filetype"]).arg(path).output() {
            if out.status.success() {
                let mime = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if !mime.is_empty() {
                    return mime;
                }
            }
        }
    }
    guessed_mime(path)
}

fn mime_alias_pairs() -> &'static [(String, String)] {
    static PAIRS: OnceLock<Vec<(String, String)>> = OnceLock::new();
    PAIRS.get_or_init(|| {
        let mut pairs = Vec::new();
        let mut files = vec![PathBuf::from("/usr/share/mime/aliases")];
        if let Some(home) = std::env::var_os("XDG_DATA_HOME") {
            files.push(PathBuf::from(home).join("mime/aliases"));
        } else {
            files.push(home_dir().join(".local/share/mime/aliases"));
        }
        for file in files {
            let Ok(raw) = fs::read_to_string(file) else { continue };
            for line in raw.lines() {
                let line = line.trim();
                if line.is_empty() || line.starts_with('#') {
                    continue;
                }
                let mut parts = line.split_whitespace();
                if let (Some(alias), Some(canon)) = (parts.next(), parts.next()) {
                    pairs.push((alias.to_string(), canon.to_string()));
                }
            }
        }
        pairs
    })
}

/// Desktop type, guessed type, and every alias of those, so Open With and defaults stay in sync.
fn push_mime(mimes: &mut Vec<String>, mime: String) {
    if !mime.is_empty() && !mimes.iter().any(|m| m == &mime) {
        mimes.push(mime);
    }
}

fn mime_family(path: &Path) -> Vec<String> {
    let mut mimes = Vec::new();
    push_mime(&mut mimes, mime_for(path));
    push_mime(&mut mimes, guessed_mime(path));
    if mimes.iter().any(|m| m.starts_with("text/") && m != "text/plain") {
        push_mime(&mut mimes, "text/plain".into());
    }
    let seed = mimes.clone();
    for mime in seed {
        for (alias, canon) in mime_alias_pairs() {
            if alias == &mime || canon == &mime {
                push_mime(&mut mimes, alias.clone());
                push_mime(&mut mimes, canon.clone());
            }
        }
    }
    mimes
}

fn parse_desktop(path: &Path) -> Option<AppInfo> {
    let raw = fs::read_to_string(path).ok()?;
    let (mut in_entry, mut name, mut exec, mut icon) = (false, None, None, None);
    let (mut app, mut hidden) = (false, false);
    for line in raw.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            if in_entry {
                break;
            }
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_entry {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            match k {
                "Type" => app = v == "Application",
                "Name" => name = Some(v.to_string()),
                "Exec" => exec = Some(v.to_string()),
                "Icon" => icon = Some(v.to_string()),
                "NoDisplay" | "Hidden" => hidden |= v == "true",
                _ => {}
            }
        }
    }
    if app && !hidden {
        Some(AppInfo { id: String::new(), name: name?, exec: exec?, icon })
    } else {
        None
    }
}

pub fn apps_for(path: &Path) -> Vec<AppInfo> {
    let mimes = mime_family(path);
    let mut ids: Vec<String> = Vec::new();
    let mut push = |list: &str| {
        for id in list.split(';').map(str::trim).filter(|s| !s.is_empty()) {
            if !ids.iter().any(|x| x == id) {
                ids.push(id.to_string());
            }
        }
    };
    let config_home = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|| home_dir().join(".config"));
    let mut assoc_files = vec![config_home.join("mimeapps.list")];
    assoc_files.extend(data_dirs().into_iter().map(|d| d.join("applications/mimeapps.list")));
    for f in assoc_files {
        let Ok(raw) = fs::read_to_string(&f) else { continue };
        let mut section = String::new();
        for line in raw.lines() {
            let line = line.trim();
            if line.starts_with('[') {
                section = line.to_string();
            } else if section == "[Default Applications]" || section == "[Added Associations]" {
                if let Some((m, v)) = line.split_once('=') {
                    if mimes.iter().any(|x| x == m) {
                        push(v);
                    }
                }
            }
        }
    }
    for d in data_dirs() {
        let Ok(raw) = fs::read_to_string(d.join("applications/mimeinfo.cache")) else { continue };
        for line in raw.lines() {
            if let Some((m, v)) = line.split_once('=') {
                if mimes.iter().any(|x| x == m) {
                    push(v);
                }
            }
        }
    }
    let mut out = Vec::new();
    for id in ids {
        let found = data_dirs().into_iter().map(|d| d.join("applications").join(&id)).find_map(|p| parse_desktop(&p));
        if let Some(mut app) = found {
            app.id = id;
            if !out.iter().any(|a: &AppInfo| a.name == app.name) {
                out.push(app);
            }
        }
    }
    out
}

/// Apps that can open every selected file. A mixed selection keeps only the shared apps.
pub fn apps_for_paths(paths: &[PathBuf]) -> Vec<AppInfo> {
    let files: Vec<&PathBuf> = paths.iter().filter(|p| p.is_file()).collect();
    let Some(first) = files.first() else { return Vec::new() };
    let mut apps = apps_for(first);
    for path in files.iter().skip(1) {
        let ids: std::collections::HashSet<String> = apps_for(path).into_iter().map(|a| a.id).collect();
        apps.retain(|a| ids.contains(&a.id));
    }
    apps
}

fn split_exec(s: &str) -> Vec<String> {
    let (mut out, mut cur, mut in_q, mut has) = (Vec::new(), String::new(), false, false);
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                in_q = !in_q;
                has = true;
            }
            '\\' if in_q => {
                if let Some(n) = chars.next() {
                    cur.push(n);
                }
            }
            c if c.is_whitespace() && !in_q => {
                if has || !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                    has = false;
                }
            }
            c => cur.push(c),
        }
    }
    if has || !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Expands the desktop-entry field codes (%f %F %u %U ...) into a program and its arguments.
pub fn exec_args(exec: &str, paths: &[PathBuf]) -> Option<(String, Vec<String>)> {
    let tokens = split_exec(exec);
    let (bin, rest) = tokens.split_first()?;
    let first = paths.first().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
    let mut args: Vec<String> = Vec::new();
    let mut used = false;
    for t in rest {
        match t.as_str() {
            "%F" | "%U" => {
                args.extend(paths.iter().map(|p| p.to_string_lossy().into_owned()));
                used = true;
            }
            "%f" | "%u" => {
                args.push(first.clone());
                used = true;
            }
            "%i" | "%c" | "%k" => {}
            other => {
                let mut a = other.to_string();
                for code in ["%f", "%u", "%F", "%U"] {
                    if a.contains(code) {
                        a = a.replace(code, &first);
                        used = true;
                    }
                }
                args.push(a.replace("%%", "%"));
            }
        }
    }
    if !used {
        args.extend(paths.iter().map(|p| p.to_string_lossy().into_owned()));
    }
    Some((bin.clone(), args))
}

pub fn launch_app(app: &AppInfo, paths: &[PathBuf]) -> bool {
    let Some((bin, args)) = exec_args(&app.exec, paths) else { return false };
    let child = Command::new(bin)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
    match child {
        Ok(mut c) => {
            std::thread::spawn(move || {
                let _ = c.wait();
            });
            true
        }
        Err(_) => false,
    }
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
    let name = src.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "link".into());
    let dst = unique_dest(dest_dir, &format!("Link to {name}"), true);
    std::os::unix::fs::symlink(src, &dst)?;
    Ok(dst)
}

pub fn duplicate_path(path: &Path) -> Result<PathBuf, String> {
    let parent = path.parent().ok_or("no parent folder")?;
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "copy".into());
    let is_dir = fs::symlink_metadata(path).map(|m| m.is_dir()).unwrap_or(false);
    let dest = unique_dest(parent, &name, is_dir);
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
        let uri = path_to_file_uri(path);
        run(Command::new("gio").args(["mount", &uri]))?;
        return Ok(path.to_path_buf());
    }
    Err("Install udisks2 to mount ISO images".into())
}

pub fn extract_to(archive: &Path, dest_parent: &Path) -> Result<PathBuf, String> {
    let mut stem = archive.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    if stem.ends_with(".tar") {
        stem.truncate(stem.len() - 4);
    }
    let out = unique_dest(dest_parent, &stem, true);
    fs::create_dir(&out).map_err(|e| e.to_string())?;
    if let Err(e) = extract_into(archive, &out) {
        let _ = fs::remove_dir_all(&out);
        return Err(e);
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
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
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
        let uri = path_to_file_uri(&f);
        assert!(uri.contains("%20"));
        assert_eq!(file_uri_to_path(&uri).as_deref(), Some(f.as_path()));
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
        perform_undo(undo).unwrap();
        assert_eq!(fs::read_to_string(dst.join("note.txt")).unwrap(), "old");
        perform_redo(Undo::CopiedOver { created: t.created, displaced: t.displaced }).unwrap();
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
        delete_permanently(&[leftover.clone()]).unwrap();
        assert!(!leftover.exists());
        let info = d.join("data/Trash/info").join(format!("{}.trashinfo", leftover.file_name().unwrap().to_string_lossy()));
        assert!(!info.exists(), "trashinfo left behind");
        let _ = fs::remove_dir_all(&d);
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

    #[test]
    fn browsing_an_appimage_does_not_execute_it() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let d = tmpdir("appimage-exec");
        unsafe {
            std::env::set_var("HOME", &d);
            std::env::set_var("XDG_CACHE_HOME", d.join("cache"));
        }
        let marker = d.join("ran");
        let app = d.join("marker.AppImage");
        fs::write(&app, format!("#!/bin/sh\necho ran > '{}'\n", marker.display())).unwrap();
        fs::set_permissions(&app, fs::Permissions::from_mode(0o755)).unwrap();
        let _ = make_thumbnail(&app);
        assert!(!marker.exists(), "thumbnail extraction executed the AppImage");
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
