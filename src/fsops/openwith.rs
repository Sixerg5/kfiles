//! openwith support for kfiles.

use super::*;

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

pub(crate) fn data_dirs() -> Vec<PathBuf> {
    let mut v = vec![std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).unwrap_or_else(|| home_dir().join(".local/share"))];
    let dirs = std::env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".into());
    v.extend(dirs.split(':').filter(|s| !s.is_empty()).map(PathBuf::from));
    v
}

pub(crate) fn guessed_mime(path: &Path) -> String {
    if path.is_dir() {
        return "inode/directory".into();
    }
    mime_guess::from_path(path).first_raw().unwrap_or("application/octet-stream").to_string()
}

/// MIME type the desktop uses to open this file. `mime_guess` often disagrees
/// (`video/x-matroska` vs `video/matroska`), and a default saved under the wrong
/// name never takes effect.
pub(crate) fn mime_for(path: &Path) -> String {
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

pub(crate) fn mime_alias_pairs() -> &'static [(String, String)] {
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
pub(crate) fn push_mime(mimes: &mut Vec<String>, mime: String) {
    if !mime.is_empty() && !mimes.iter().any(|m| m == &mime) {
        mimes.push(mime);
    }
}

pub(crate) fn mime_family(path: &Path) -> Vec<String> {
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

pub(crate) fn parse_desktop(path: &Path) -> Option<AppInfo> {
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

pub(crate) fn split_exec(s: &str) -> Vec<String> {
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

