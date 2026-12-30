//! icons support for kfiles.

use super::*;

// ----------------------------------------------------------------------------------------------
// Icons (freedesktop icon theme) and thumbnails (freedesktop thumbnail cache)
// ----------------------------------------------------------------------------------------------

pub(crate) static ICON_THEME: OnceLock<String> = OnceLock::new();
pub(crate) static ICON_CACHE: LazyLock<Mutex<HashMap<String, Option<Arc<Path>>>>> = LazyLock::new(Default::default);
/// Window scale in thousandths. GPUI maps one PNG pixel to one logical pixel, so a
/// 2× raster shown at the UI size is scaled back down and the strokes go soft.
static ICON_SCALE_MILLI: AtomicU32 = AtomicU32::new(1000);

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
    if let Ok(mut cache) = ICON_CACHE.lock() {
        cache.clear();
    }
}

pub fn icon_for_path(path: &Path) -> Option<Arc<Path>> {
    resolve_icon(path, path.is_dir())
}

/// Largest canvas we ask GPUI to rasterize theme SVGs onto. Grid icons go up to 160 px,
/// and many Breeze files declare a 16–32 px width even when the artwork is detailed.
pub(crate) const ICON_CANVAS: u32 = 192;

/// Remember the window scale so icon rasters match the pixels on screen.
pub fn set_icon_scale(scale: f32) {
    let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let milli = (scale * 1000.0).round() as u32;
    ICON_SCALE_MILLI.store(milli.max(1), AtomicOrdering::Relaxed);
}

/// Rasterize a theme SVG at the size it will occupy on screen.
pub fn icon_raster_px(size: f32) -> u32 {
    let scale = ICON_SCALE_MILLI.load(AtomicOrdering::Relaxed) as f32 / 1000.0;
    ((size * scale).round() as u32).max(1)
}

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

pub fn lookup_icon_in(theme: &str, name: &str) -> Option<Arc<Path>> {
    [22, 24, 32, 48, 256].into_iter().find_map(|size| {
        freedesktop_icons::lookup(name).with_size(size).force_svg().with_theme(theme).with_cache().find()
    }).or_else(|| freedesktop_icons::lookup(name).with_theme(theme).with_cache().find())
    .map(|p| {
        let resolved = fs::canonicalize(&p).unwrap_or(p);
        Arc::from(prepare_icon(resolved.as_path()).as_path())
    })
}

pub fn lookup_icon(names: &[String]) -> Option<Arc<Path>> {
    let theme = ICON_THEME.get().map(String::as_str).unwrap_or("hicolor");
    let key = format!("{theme}|{}", names.join("|"));
    if let Some(hit) = ICON_CACHE.lock().ok()?.get(&key) {
        return hit.clone();
    }
    let found = names.iter().find_map(|n| {
        // Toolbar icons live at 22px in Fluent; asking only for 256 missed some action icons.
            [theme, "breeze-dark", "breeze", "hicolor"].into_iter().find_map(|theme| {
            [22, 24, 32, 48, 256].into_iter().find_map(|size| {
                freedesktop_icons::lookup(n).with_size(size).force_svg().with_theme(theme).with_cache().find()
            }).or_else(|| freedesktop_icons::lookup(n).with_theme(theme).with_cache().find())
        })
    });
    let found: Option<Arc<Path>> = found.map(|p| {
        let resolved = fs::canonicalize(&p).unwrap_or(p);
        Arc::from(prepare_icon(resolved.as_path()).as_path())
    });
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

pub(crate) fn svg_text_is_monochrome(text: &str) -> bool {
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

/// Fluent and Breeze action icons paint with the theme text colour. Those need a tint
/// so they stay readable on both light and dark menus.
pub fn svg_uses_theme_paint(path: &Path) -> bool {
    fs::read_to_string(path)
        .map(|text| text.contains("currentColor") || text.contains("ColorScheme-"))
        .unwrap_or(false)
}

/// Fluent symbolic icons bake one gray fill and omit `currentColor`. Those still
/// need a tint, or they disappear on a light menu.
pub fn svg_is_single_paint(path: &Path) -> bool {
    static CACHE: LazyLock<Mutex<HashMap<PathBuf, bool>>> = LazyLock::new(Default::default);
    if let Some(hit) = CACHE.lock().ok().and_then(|c| c.get(path).copied()) {
        return hit;
    }
    let single = fs::read_to_string(path).map(|text| svg_text_is_single_paint(&text)).unwrap_or(false);
    if let Ok(mut cache) = CACHE.lock() {
        cache.insert(path.to_path_buf(), single);
    }
    single
}

pub(crate) fn svg_text_is_single_paint(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    if lower.contains("url(") || lower.contains("<image") || lower.contains("gradient") || lower.contains("stop-color") {
        return false;
    }
    let bytes = lower.as_bytes();
    let mut fills: Vec<String> = Vec::new();
    let mut colors: Vec<String> = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let rest = &lower[i..];
        let key = ["fill", "stroke", "color"].into_iter().find(|key| {
            if !rest.starts_with(key) {
                return false;
            }
            let prev_ok = i == 0 || {
                let c = bytes[i - 1];
                !c.is_ascii_alphanumeric() && c != b'-'
            };
            let after = rest[key.len()..].trim_start();
            prev_ok && (after.starts_with('=') || after.starts_with(':'))
        });
        let Some(key) = key else {
            i += 1;
            continue;
        };
        let mut j = i + key.len();
        while j < bytes.len() && bytes[j].is_ascii_whitespace() {
            j += 1;
        }
        if j < bytes.len() && (bytes[j] == b'=' || bytes[j] == b':') {
            j += 1;
        }
        while j < bytes.len() && bytes[j].is_ascii_whitespace() {
            j += 1;
        }
        let quote = if j < bytes.len() && (bytes[j] == b'"' || bytes[j] == b'\'') {
            let q = bytes[j];
            j += 1;
            Some(q)
        } else {
            None
        };
        let start = j;
        while j < bytes.len() {
            let c = bytes[j];
            if quote == Some(c) || (quote.is_none() && (c.is_ascii_whitespace() || c == b';' || c == b'/' || c == b'>' || c == b'"' || c == b'\'')) {
                break;
            }
            j += 1;
        }
        let value = lower[start..j].trim();
        if !value.is_empty() && !matches!(value, "none" | "transparent" | "currentcolor" | "inherit") {
            if value.starts_with('#') || value.starts_with("rgb") || value.chars().all(|c| c.is_ascii_alphabetic()) {
                if key == "color" {
                    colors.push(value.to_string());
                } else {
                    fills.push(value.to_string());
                }
            } else {
                return false;
            }
        }
        i = j.max(i + 1);
    }
    // `color` is only a fallback. Fluent symbolic icons often set color="#000000"
    // on a path that already paints with its own fill.
    let mut paints = if fills.is_empty() { colors } else { fills };
    paints.sort();
    paints.dedup();
    paints.len() == 1
}

/// True when the middle of a folder icon is see-through, so a preview can sit
/// behind the outline instead of covering it.
pub fn icon_body_is_hollow(path: &Path) -> bool {
    static CACHE: LazyLock<Mutex<HashMap<PathBuf, bool>>> = LazyLock::new(Default::default);
    if let Some(hit) = CACHE.lock().ok().and_then(|c| c.get(path).copied()) {
        return hit;
    }
    let hollow = image::open(path)
        .ok()
        .map(|img| {
            let img = img.to_rgba8();
            if img.width() < 4 || img.height() < 4 {
                return false;
            }
            let x = img.width() / 2;
            let y = img.height() * 3 / 5;
            img.get_pixel(x, y)[3] < 20
        })
        .unwrap_or(false);
    if let Ok(mut cache) = CACHE.lock() {
        cache.insert(path.to_path_buf(), hollow);
    }
    hollow
}

/// Scale a thumbnail or folder preview to the pixels it occupies on screen.
/// GPUI has no mipmaps, so a 192 px preview drawn into a small folder slot aliases.
pub fn display_bitmap(path: &Path, w: u32, h: u32) -> PathBuf {
    let w = w.max(1);
    let h = h.max(1);
    let Ok(meta) = fs::metadata(path) else { return path.to_path_buf() };
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let key = format!("{:x}", md5::compute(format!("{}:{mtime}:{w}x{h}:fit1", path.display()).as_bytes()));
    let dir = cache_dir().join("preview-fit");
    let out = dir.join(format!("{key}.png"));
    if out.is_file() {
        return out;
    }
    let Ok(img) = image::open(path) else { return path.to_path_buf() };
    if img.width() == w && img.height() == h {
        return path.to_path_buf();
    }
    let fitted = img.resize_to_fill(w, h, image::imageops::FilterType::Lanczos3);
    if fs::create_dir_all(&dir).is_err() || fitted.save(&out).is_err() {
        return path.to_path_buf();
    }
    out
}

/// True when a rasterized icon actually paints pixels. A theme file that resolves
/// but draws nothing should fall through to the next name or theme.
pub fn raster_has_ink(path: &Path) -> bool {
    let Ok(bytes) = fs::read(path) else { return false };
    if !bytes.starts_with(b"\x89PNG") {
        return path.is_file();
    }
    let Ok(img) = image::load_from_memory(&bytes) else { return false };
    img.to_rgba8().pixels().filter(|p| p[3] > 20).count() > 8
}

pub(crate) fn raster_svg(path: &Path, px: u32, tint: Option<u32>) -> Option<Vec<u8>> {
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

pub(crate) fn tint_pixmap(pixmap: &mut resvg::tiny_skia::Pixmap, color: u32) {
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

pub(crate) fn rewrite_svg_canvas(svg: &str, px: u32) -> Option<String> {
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

pub(crate) fn svg_attr_value(tag: &str, name: &str) -> Option<String> {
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

pub(crate) fn parse_svg_len(raw: &str) -> Option<f32> {
    let s = raw.trim().trim_end_matches("px").trim();
    s.parse::<f32>().ok().filter(|v| *v > 0.0)
}

pub(crate) fn strip_svg_attr(tag: &str, name: &str) -> String {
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

pub(crate) fn resolve_icon(path: &Path, is_dir: bool) -> Option<Arc<Path>> {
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
pub(crate) fn file_icon_key(path: &Path) -> String {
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

pub(crate) fn folder_icon_spec(path: &Path) -> Option<String> {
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

pub fn file_uri(path: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/")).join(path)
    };
    let mut uri = String::from("file://");
    for &b in abs.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~/".contains(&b) {
            uri.push(b as char);
        } else {
            uri.push_str(&format!("%{b:02X}"));
        }
    }
    uri
}

pub(crate) fn thumb_cache_path(path: &Path, size_dir: &str) -> PathBuf {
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

pub(crate) fn luma(px: &image::Rgba<u8>) -> u8 {
    ((px[0] as u16 * 3 + px[1] as u16 * 6 + px[2] as u16) / 10) as u8
}

/// Dolphin/KDE video thumbnails have light sprocket holes on dark strips at both sides.
pub(crate) fn image_has_film_strip(img: &image::RgbaImage) -> bool {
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

pub(crate) fn video_thumb_has_film_strip(path: &Path) -> bool {
    image::open(path).ok().map(|img| image_has_film_strip(&img.to_rgba8())).unwrap_or(false)
}

/// Draws the film-strip edges Dolphin puts on video thumbnails.
pub(crate) fn decorate_video_thumb(img: &mut image::RgbaImage) {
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

pub(crate) fn write_thumb_png(img: &image::RgbaImage, out: &Path, uri: &str, mtime: u64) -> Option<()> {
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

pub(crate) fn grab_video_frame(path: &Path, raw: &Path, seek: &str) -> bool {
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

pub(crate) fn load_for_thumbnail(path: &Path, kind: ThumbKind, tmp: &Path) -> Option<image::DynamicImage> {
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
pub(crate) fn appimage_squashfs_offset(path: &Path) -> Option<u64> {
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

pub(crate) fn safe_archive_member(name: &Path) -> Option<PathBuf> {
    if name.as_os_str().is_empty() || name.is_absolute() {
        return None;
    }
    if name.components().any(|c| !matches!(c, std::path::Component::Normal(_))) {
        return None;
    }
    Some(name.to_path_buf())
}

pub(crate) fn extract_appimage_members(app: &Path, offset: u64, work: &Path, members: &[PathBuf]) -> bool {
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

pub(crate) fn appimage_root_icons(app: &Path) -> Vec<PathBuf> {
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

pub(crate) fn load_appimage_icon(path: &Path, tmp: &Path) -> Option<image::DynamicImage> {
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

pub(crate) fn open_icon_image(path: &Path, tmp: &Path) -> Option<image::DynamicImage> {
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

pub(crate) fn folder_preview_cache_path(dir: &Path) -> PathBuf {
    cache_dir()
        .join("folder-previews")
        .join(format!("{:x}.png", md5::compute(format!("v5:{}", dir.display()).as_bytes())))
}

pub(crate) fn folder_preview_slot_path(dir: &Path, slot: usize) -> PathBuf {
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

pub(crate) fn preview_fresh(path: &Path, modified: Option<SystemTime>) -> bool {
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

pub(crate) fn collect_preview_media(dir: &Path, depth: u8, budget: &mut usize, images: &mut Vec<PathBuf>, videos: &mut Vec<PathBuf>) {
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
        if hidden_name(&name) {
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

pub(crate) fn save_folder_preview_slot(src: &Path, dest: &Path) -> Option<()> {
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

