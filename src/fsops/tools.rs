//! tools support for kfiles.

use super::*;

// ----------------------------------------------------------------------------------------------
// External tools: terminal, archives
// ----------------------------------------------------------------------------------------------

pub(crate) fn which(bin: &str) -> Option<PathBuf> {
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

pub(crate) fn ffprobe_pix_fmt(path: &Path) -> Option<String> {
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
pub(crate) fn unquote_git_path(raw: &str) -> String {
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
pub(crate) fn git_readonly() -> Command {
    crate::cmd::git()
}

pub(crate) fn git_key_can_execute(key: &str, value: &str) -> bool {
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
pub(crate) fn git_repo_runs_commands(dir: &str) -> bool {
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

pub(crate) fn run(cmd: &mut Command) -> Result<(), String> {
    let out = cmd.output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let line = stderr.lines().find(|l| !l.trim().is_empty()).unwrap_or("command failed");
        let name = Path::new(cmd.get_program()).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "command".into());
        Err(format!("{name}: {line}"))
    }
}

pub fn extract(archive: &Path) -> Result<PathBuf, String> {
    let parent = archive.parent().ok_or("no parent folder")?;
    let fname = archive.file_name().unwrap_or_default();
    let stem = archive_extract_name(archive);
    let out = unique_dest_os(parent, &stem, true);
    fs::create_dir(&out).map_err(|e| e.to_string())?;
    let res = if which("bsdtar").is_some() {
        run(Command::new("bsdtar").arg("-xf").arg(archive).arg("-C").arg(&out))
    } else if fname.to_string_lossy().to_lowercase().ends_with(".zip") && which("unzip").is_some() {
        run(Command::new("unzip").arg("-q").arg(archive).arg("-d").arg(&out))
    } else if which("7z").is_some() {
        run(Command::new("7z").arg("x").arg(format!("-o{}", out.display())).arg(archive))
    } else {
        run(Command::new("tar").arg("-xf").arg(archive).arg("-C").arg(&out))
    };
    if let Err(e) = res {
        return Err(cleanup_dir(&out, format!("Couldn't extract: {e}")));
    }
    Ok(out)
}

pub fn compress_as(paths: &[PathBuf], kind: &str) -> Result<PathBuf, String> {
    let parent = paths.first().and_then(|p| p.parent()).ok_or("nothing to compress")?.to_path_buf();
    let mixed = paths.iter().any(|p| p.parent() != Some(parent.as_path()));
    if mixed {
        return compress_mixed(paths, kind, &parent);
    }
    let mut base = if paths.len() == 1 {
        paths[0].file_name().unwrap_or_else(|| OsStr::new("Archive")).to_os_string()
    } else {
        OsString::from("Archive")
    };
    base.push(match kind {
        "tar" => ".tar",
        "tgz" => ".tar.gz",
        "7z" => ".7z",
        _ => ".zip",
    });
    let out = unique_dest_os(&parent, &base, false);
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
    if let Err(e) = res {
        return Err(cleanup_file(&out, format!("Couldn't compress: {e}")));
    }
    Ok(out)
}

/// Search results can come from several folders. Stage copies under unique names
/// so the archive gets every selected file, including two files that share a name.
pub(crate) fn compress_mixed(paths: &[PathBuf], kind: &str, parent: &Path) -> Result<PathBuf, String> {
    let stage = parent.join(format!(".kfiles-compress-{}", std::process::id()));
    if stage.exists() {
        fs::remove_dir_all(&stage).map_err(|e| format!("Couldn't clear the compress stage: {e}"))?;
    }
    fs::create_dir(&stage).map_err(|e| e.to_string())?;
    let staged = (|| {
        let mut names = Vec::new();
        for path in paths {
            let name = path.file_name().unwrap_or_else(|| OsStr::new("item"));
            let is_dir = fs::symlink_metadata(path).map(|m| m.is_dir()).unwrap_or(false);
            let dest = unique_dest_os(&stage, name, is_dir);
            copy_recursive(path, &dest).map_err(|e| e.to_string())?;
            names.push(dest);
        }
        compress_as(&names, kind)
    })();
    let made = match staged {
        Ok(made) => made,
        Err(e) => {
            return Err(cleanup_dir(&stage, e));
        }
    };
    // compress_as wrote the archive next to the staged copies. Move it out before the stage is removed.
    let name = made.file_name().ok_or("Couldn't compress")?;
    let dest = unique_dest_os(parent, name, false);
    let moved = fs::rename(&made, &dest).map_err(|e| e.to_string());
    if let Err(e) = fs::remove_dir_all(&stage) {
        if e.kind() != io::ErrorKind::NotFound {
            return Err(format!("{}; also couldn't remove the compress stage: {e}", moved.as_ref().err().cloned().unwrap_or_else(|| "Compressed".into())));
        }
    }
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

pub(crate) fn split_remote(uri: &str) -> Option<(String, String, Option<String>, Option<String>, String)> {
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

pub(crate) fn gvfs_matches(name: &str, scheme: &str, host: &str, user: Option<&str>, share: Option<&str>) -> bool {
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

pub(crate) fn uri_from_gvfs(name: &str) -> Option<String> {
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

pub(crate) fn extract_into(archive: &Path, dest: &Path) -> Result<(), String> {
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

pub(crate) fn archive_top_level(archive: &Path) -> Vec<String> {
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

pub(crate) fn cache_home() -> PathBuf {
    std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from).unwrap_or_else(|| home_dir().join(".cache"))
}

pub(crate) fn safe_member(rel: &str) -> Option<PathBuf> {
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

pub(crate) fn parse_7z_slt(text: &str) -> Vec<ArchiveMember> {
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

pub(crate) fn parse_tar_tv(text: &str) -> Vec<ArchiveMember> {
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

pub(crate) fn parse_plain_list(text: &str) -> Vec<ArchiveMember> {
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

pub(crate) fn with_implied_dirs(members: Vec<ArchiveMember>) -> Vec<ArchiveMember> {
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

pub(crate) fn archive_child_entry(archive: &Path, rel: &Path, is_dir: bool, size: u64) -> Entry {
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
        trash_id: None,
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
    if stage.exists() {
        fs::remove_dir_all(&stage).map_err(|e| format!("Couldn't clear the archive stage: {e}"))?;
    }
    if packed.exists() {
        fs::remove_file(&packed).map_err(|e| format!("Couldn't clear the packed archive: {e}"))?;
    }
    fs::create_dir(&stage).map_err(|e| e.to_string())?;
    let result = (|| {
        extract_into(archive, &stage)?;
        let dest_dir = if inner.as_os_str().is_empty() { stage.clone() } else { stage.join(inner) };
        fs::create_dir_all(&dest_dir).map_err(|e| e.to_string())?;
        for src in items {
            if src == archive || archive.starts_with(src) {
                return Err("Can't add an archive to itself.".into());
            }
            let name = src.file_name().ok_or("An item has no name.")?;
            let is_dir = fs::symlink_metadata(src).map(|m| m.is_dir()).unwrap_or(false);
            let dest = unique_dest_os(&dest_dir, name, is_dir);
            copy_into_stage(src, &dest)?;
        }
        pack_stage(&stage, &packed, archive)?;
        fs::rename(&packed, archive).map_err(|e| format!("Couldn't replace the archive: {e}"))?;
        Ok(())
    })();
    finish_archive_stage(&stage, &packed, result)
}

/// Drop or paste into an archive. Copies the files and leaves the originals in place.
pub fn drop_into_archive(archive: &Path, inner: &Path, items: &[PathBuf]) -> Result<(), String> {
    add_to_archive(archive, inner, items)
}

pub(crate) fn copy_into_stage(src: &Path, dest: &Path) -> Result<(), String> {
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

pub(crate) fn pack_stage(stage: &Path, out: &Path, original: &Path) -> Result<(), String> {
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
    if stage.exists() {
        fs::remove_dir_all(&stage).map_err(|e| format!("Couldn't clear the extract stage: {e}"))?;
    }
    fs::create_dir(&stage).map_err(|e| e.to_string())?;
    let extracted = extract_members_into(archive, members, &stage);
    if let Err(e) = extracted {
        return Err(cleanup_dir(&stage, e));
    }
    let mut placed = Vec::new();
    let moved = (|| {
        let rd = fs::read_dir(&stage).map_err(|e| e.to_string())?;
        for entry in rd.flatten() {
            let name = entry.file_name();
            let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
            let target = unique_dest_os(dest, &name, is_dir);
            fs::rename(entry.path(), &target).map_err(|e| e.to_string())?;
            placed.push(target);
        }
        Ok::<_, String>(())
    })();
    match moved {
        Ok(()) => {
            if stage.exists() {
                fs::remove_dir_all(&stage).map_err(|e| format!("Couldn't remove the extract stage: {e}"))?;
            }
            Ok(placed)
        }
        Err(e) => Err(cleanup_dir(&stage, e)),
    }
}

pub(crate) fn extract_members_into(archive: &Path, members: &[PathBuf], dest: &Path) -> Result<(), String> {
    if which("bsdtar").is_some() {
        let mut cmd = Command::new("bsdtar");
        cmd.arg("-xf").arg(archive).arg("-C").arg(dest).arg("--");
        for n in members {
            cmd.arg(n);
        }
        if run(&mut cmd).is_ok() {
            return Ok(());
        }
    }
    if which("7z").is_some() {
        let mut cmd = Command::new("7z");
        cmd.arg("x").arg("-y").arg(format!("-o{}", dest.display())).arg(archive);
        for n in members {
            cmd.arg(n);
        }
        if run(&mut cmd).is_ok() {
            return Ok(());
        }
    }
    if which("unzip").is_some() {
        let mut cmd = Command::new("unzip");
        cmd.arg("-q").arg("-o").arg(archive).args(members).arg("-d").arg(dest);
        if run(&mut cmd).is_ok() {
            return Ok(());
        }
    }
    Err("Couldn't extract from this archive".into())
}

pub(crate) fn archive_open_paths(archive: &Path, member: &Path) -> (PathBuf, PathBuf) {
    let key = format!("{:x}", md5::compute(format!("{}:{}", archive.display(), member.display()).as_bytes()));
    let dir = cache_dir().join("archive-open").join(key);
    (dir.clone(), dir.join(".kfiles-stamp"))
}

pub(crate) fn archive_cache_file(dir: &Path, member: &Path) -> Option<PathBuf> {
    let nested = dir.join(member);
    if nested.is_file() {
        return Some(nested);
    }
    let flat = dir.join(member.file_name()?);
    flat.is_file().then_some(flat)
}


/// Archive members open from a cache copy. A copy the user edited is kept instead of
/// being replaced by the old archive bytes, and the app can write it back.
pub fn extract_archive_file(archive: &Path, member: &Path) -> Result<PathBuf, String> {
    let (dir, stamp) = archive_open_paths(archive, member);
    if let Some(existing) = archive_cache_file(&dir, member) {
        let edited = fs::metadata(&existing)
            .and_then(|m| m.modified())
            .ok()
            .zip(fs::metadata(&stamp).and_then(|m| m.modified()).ok())
            .is_some_and(|(file_time, stamp_time)| file_time > stamp_time);
        if edited {
            return Ok(existing);
        }
    }
    let _ = fs::remove_dir_all(&dir);
    extract_archive_members(archive, &[member.to_path_buf()], &dir)?;
    let out = archive_cache_file(&dir, member).ok_or("Extracted file is missing")?;
    let _ = fs::set_permissions(&out, fs::Permissions::from_mode(0o644));
    let _ = fs::write(&stamp, b"extracted");
    Ok(out)
}

/// Replaces one member inside a writable archive with the edited cache copy.
pub fn replace_archive_member(archive: &Path, member: &Path, source: &Path) -> Result<(), String> {
    if !archive_writable(archive) {
        return Err("This archive can't be changed. Extract it first.".into());
    }
    let parent = archive.parent().ok_or("The archive has no folder.")?;
    let stage = parent.join(format!(".kfiles-archive-{}", std::process::id()));
    let packed = parent.join(format!(".kfiles-archive-out-{}", std::process::id()));
    if stage.exists() {
        fs::remove_dir_all(&stage).map_err(|e| format!("Couldn't clear the archive stage: {e}"))?;
    }
    if packed.exists() {
        fs::remove_file(&packed).map_err(|e| format!("Couldn't clear the packed archive: {e}"))?;
    }
    fs::create_dir(&stage).map_err(|e| e.to_string())?;
    let result = (|| {
        extract_into(archive, &stage)?;
        let dest = stage.join(member);
        if let Some(dir) = dest.parent() {
            fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        fs::copy(source, &dest).map_err(|e| e.to_string())?;
        pack_stage(&stage, &packed, archive)?;
        fs::rename(&packed, archive).map_err(|e| format!("Couldn't replace the archive: {e}"))?;
        Ok(())
    })();
    finish_archive_stage(&stage, &packed, result)
}

fn finish_archive_stage(stage: &Path, packed: &Path, result: Result<(), String>) -> Result<(), String> {
    let result = match result {
        Ok(()) => Ok(()),
        Err(e) => Err(cleanup_file(packed, cleanup_dir(stage, e))),
    };
    if result.is_ok() {
        if stage.exists() {
            fs::remove_dir_all(stage).map_err(|e| format!("Couldn't remove the archive stage: {e}"))?;
        }
        if packed.exists() {
            fs::remove_file(packed).map_err(|e| format!("Couldn't remove the packed archive: {e}"))?;
        }
    }
    result
}

pub struct RichPreview {
    pub image: Option<PathBuf>,
    pub text: Option<String>,
    pub rows: Vec<(String, String)>,
}

pub(crate) fn preview_cache_png(path: &Path, tag: &str) -> PathBuf {
    let dir = cache_dir().join("preview");
    let _ = fs::create_dir_all(&dir);
    let key = format!("{:x}", md5::compute(format!("{}:{tag}", path.display()).as_bytes()));
    dir.join(format!("{key}.png"))
}

pub(crate) fn run_ok(cmd: &mut Command) -> bool {
    cmd.output().map(|o| o.status.success()).unwrap_or(false)
}

pub(crate) fn cmd_stdout(cmd: &mut Command) -> Option<String> {
    let out = cmd.output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

pub(crate) fn strip_xml(xml: &str) -> String {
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

pub(crate) fn office_text(path: &Path) -> Option<String> {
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

pub(crate) fn epub_text(path: &Path) -> Option<String> {
    let listing = cmd_stdout(Command::new("unzip").args(["-Z1"]).arg(path))?;
    let page = listing.lines().find(|l| {
        let l = l.to_ascii_lowercase();
        l.ends_with(".xhtml") || l.ends_with(".html") || l.ends_with(".htm")
    })?;
    let html = cmd_stdout(Command::new("unzip").args(["-p"]).arg(path).arg(page))?;
    let text = strip_xml(&html);
    if text.is_empty() { None } else { Some(text.chars().take(4000).collect()) }
}

pub(crate) fn read_text_head(path: &Path, max: usize) -> Option<String> {
    let mut buf = vec![0u8; max];
    let n = fs::File::open(path).ok()?.read(&mut buf).ok()?;
    buf.truncate(n);
    if buf.contains(&0) {
        return None;
    }
    Some(String::from_utf8_lossy(&buf).into_owned())
}

pub(crate) fn hex_preview(path: &Path) -> Option<String> {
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

pub(crate) fn ffprobe_rows(path: &Path) -> Vec<(String, String)> {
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

pub(crate) fn pdf_rows(path: &Path) -> Vec<(String, String)> {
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

pub(crate) fn render_pdf_preview(path: &Path) -> Option<PathBuf> {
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
        fs::rename(&raw, &out).ok()?;
        Some(out)
    } else {
        let _ = fs::remove_file(&raw);
        None
    }
}

pub(crate) fn render_video_preview(path: &Path) -> Option<PathBuf> {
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

pub(crate) fn hash_cmd(bin: &str, path: &Path) -> Option<String> {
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

pub(crate) fn write_clipboard_mime(mime: &str, bytes: &[u8]) -> bool {
    if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        return write_wayland_clipboard(&[(mime, bytes)]);
    }
    write_xclip(mime, bytes)
}

pub(crate) fn write_wayland_clipboard(parts: &[(&str, &[u8])]) -> bool {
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

pub(crate) fn write_x11_clipboard(parts: &[(&str, &[u8])]) -> bool {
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

pub(crate) fn write_xclip(mime: &str, bytes: &[u8]) -> bool {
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

pub(crate) fn read_clipboard_mime(mime: &str) -> Option<Vec<u8>> {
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

