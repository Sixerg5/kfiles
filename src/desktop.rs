//! Desktop integration with Linux, KDE and GNOME: D-Bus file-manager requests,
//! single-instance handoff, shared recent files, and desktop settings.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        mpsc::{self, Receiver, Sender},
        Mutex, OnceLock,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use zbus::{
    blocking::{connection::Builder, Connection},
    fdo::{RequestNameFlags, RequestNameReply},
    interface,
};

use crate::fsops;

const APP_BUS: &str = "org.kfiles.kfiles";
const APP_PATH: &str = "/org/kfiles/kfiles";
const FM_BUS: &str = "org.freedesktop.FileManager1";
const FM_PATH: &str = "/org/freedesktop/FileManager1";
const DESKTOP_ID: &str = "kfiles.desktop";
const ICON_SVG: &str = include_str!("../packaging/kfiles.svg");
const ICON_PNG: &[u8] = include_bytes!("../packaging/kfiles.png");

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DesktopRequest {
    OpenPaths(Vec<PathBuf>),
    ShowFolders(Vec<PathBuf>),
    ShowItems(Vec<PathBuf>),
    ShowProperties(Vec<PathBuf>),
}

static REQUESTS: OnceLock<Mutex<Receiver<DesktopRequest>>> = OnceLock::new();
static CONN: Mutex<Option<Connection>> = Mutex::new(None);
static PRIMARY: Mutex<Option<bool>> = Mutex::new(None);

struct AppService {
    tx: Sender<DesktopRequest>,
}

struct FileManager1 {
    tx: Sender<DesktopRequest>,
}

#[interface(name = "org.kfiles.kfiles")]
impl AppService {
    fn open_paths(&self, uris: Vec<String>) {
        let _ = self.tx.send(DesktopRequest::OpenPaths(uris_to_paths(&uris)));
    }
}

#[interface(name = "org.freedesktop.FileManager1")]
impl FileManager1 {
    fn show_folders(&self, uris: Vec<String>, _startup_id: String) {
        let _ = self.tx.send(DesktopRequest::ShowFolders(uris_to_paths(&uris)));
    }

    fn show_items(&self, uris: Vec<String>, _startup_id: String) {
        let _ = self.tx.send(DesktopRequest::ShowItems(uris_to_paths(&uris)));
    }

    fn show_item_properties(&self, uris: Vec<String>, _startup_id: String) {
        let _ = self.tx.send(DesktopRequest::ShowProperties(uris_to_paths(&uris)));
    }
}

/// Ask a running Files window to open these paths. Returns true when that window accepted them.
pub fn handoff_to_running(paths: &[PathBuf]) -> bool {
    let Ok(conn) = Connection::session() else { return false };
    let uris: Vec<String> = paths.iter().map(|p| fsops::path_to_file_uri(p)).collect();
    conn.call_method(Some(APP_BUS), APP_PATH, Some(APP_BUS), "OpenPaths", &(uris,)).is_ok()
}

/// Become the session's Files instance and start answering desktop requests.
/// Returns false when another Files window already owns the bus name.
pub fn become_primary() -> bool {
    if REQUESTS.get().is_some() {
        return PRIMARY.lock().ok().and_then(|g| *g).unwrap_or(true);
    }
    let (tx, rx) = mpsc::channel();
    let _ = REQUESTS.set(Mutex::new(rx));
    thread::Builder::new()
        .name("kfiles-dbus".into())
        .spawn(move || run_service(tx))
        .ok();
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(2) {
        if let Ok(guard) = PRIMARY.lock() {
            if let Some(ok) = *guard {
                return ok;
            }
        }
        thread::sleep(Duration::from_millis(20));
    }
    true
}

fn run_service(tx: Sender<DesktopRequest>) {
    let built = Builder::session()
        .and_then(|b| b.serve_at(APP_PATH, AppService { tx: tx.clone() }))
        .and_then(|b| b.serve_at(FM_PATH, FileManager1 { tx }))
        .and_then(|b| b.build());
    let Ok(conn) = built else {
        set_primary(true);
        return;
    };
    let flags = RequestNameFlags::DoNotQueue;
    match conn.request_name_with_flags(APP_BUS, flags.into()) {
        Ok(RequestNameReply::PrimaryOwner | RequestNameReply::AlreadyOwner) => {}
        _ => {
            set_primary(false);
            return;
        }
    }
    maybe_claim_file_manager1(&conn);
    if let Ok(mut slot) = CONN.lock() {
        *slot = Some(conn);
    }
    set_primary(true);
    loop {
        thread::park();
    }
}

fn set_primary(ok: bool) {
    if let Ok(mut slot) = PRIMARY.lock() {
        *slot = Some(ok);
    }
}

fn maybe_claim_file_manager1(conn: &Connection) {
    if is_default_file_manager() || !name_has_owner(conn, FM_BUS) {
        let _ = conn.request_name_with_flags(FM_BUS, RequestNameFlags::DoNotQueue.into());
    }
}

fn name_has_owner(conn: &Connection, name: &str) -> bool {
    conn.call_method(
        Some("org.freedesktop.DBus"),
        "/org/freedesktop/DBus",
        Some("org.freedesktop.DBus"),
        "NameHasOwner",
        &(name,),
    )
    .ok()
    .and_then(|msg| msg.body().deserialize::<bool>().ok())
    .unwrap_or(false)
}

pub fn try_claim_file_manager1() {
    let conn = CONN.lock().ok().and_then(|g| g.clone());
    if let Some(conn) = conn {
        maybe_claim_file_manager1(&conn);
    }
}

pub fn release_file_manager1() {
    let conn = CONN.lock().ok().and_then(|g| g.clone());
    if let Some(conn) = conn {
        let _ = conn.release_name(FM_BUS);
    }
}

pub fn take_requests() -> Vec<DesktopRequest> {
    let Some(rx) = REQUESTS.get() else { return Vec::new() };
    let Ok(rx) = rx.lock() else { return Vec::new() };
    let mut out = Vec::new();
    while let Ok(req) = rx.try_recv() {
        out.push(req);
    }
    out
}

pub fn uris_to_paths(uris: &[String]) -> Vec<PathBuf> {
    uris.iter().filter_map(|u| uri_or_path(u)).collect()
}

pub fn uri_or_path(raw: &str) -> Option<PathBuf> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    if let Some(path) = fsops::file_uri_to_path(raw) {
        return Some(path);
    }
    let path = PathBuf::from(raw);
    path.is_absolute().then_some(path)
}

fn data_home() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| fsops::home_dir().join(".local/share"))
}

fn config_home() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| fsops::home_dir().join(".config"))
}

fn launch_bin() -> PathBuf {
    std::env::var_os("APPIMAGE")
        .map(PathBuf::from)
        .or_else(|| std::env::current_exe().ok())
        .unwrap_or_else(|| PathBuf::from("kfiles"))
}

fn quote_exec(path: &Path) -> String {
    let s = path.to_string_lossy();
    if s.chars().any(|c| c.is_whitespace() || matches!(c, '"' | '\'' | '\\' | '$' | '`')) {
        format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        s.into_owned()
    }
}

pub fn desktop_entry_text(exec: &Path) -> String {
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=kfiles\n\
         GenericName=File Manager\n\
         Comment=Alpha file manager inspired by Files and Dolphin\n\
         Exec={} %U\n\
         TryExec={}\n\
         Icon=kfiles\n\
         Terminal=false\n\
         Categories=System;FileManager;\n\
         MimeType=inode/directory;\n\
         StartupNotify=true\n\
         StartupWMClass=kfiles\n",
        quote_exec(exec),
        exec.display()
    )
}

/// Install a user desktop file so KDE, GNOME and other apps can launch this copy of kfiles.
pub fn install_desktop_entry() {
    let apps = data_home().join("applications");
    let icons = data_home().join("icons/hicolor/scalable/apps");
    let pngs = data_home().join("icons/hicolor/256x256/apps");
    let _ = fs::create_dir_all(&apps);
    let _ = fs::create_dir_all(&icons);
    let _ = fs::create_dir_all(&pngs);
    let exec = launch_bin();
    let _ = fs::write(apps.join(DESKTOP_ID), desktop_entry_text(&exec));
    let _ = fs::write(icons.join("kfiles.svg"), ICON_SVG);
    let _ = fs::write(pngs.join("kfiles.png"), ICON_PNG);
    remove_duplicate_launchers(&apps);
    if fsops::has_tool("update-desktop-database") {
        let _ = Command::new("update-desktop-database").arg(&apps).status();
    }
}

/// Older copies and AppImage integration can leave a second launcher named Files or kfile.
/// Keep `kfiles.desktop` and drop the extras.
fn remove_duplicate_launchers(apps: &Path) {
    let Ok(entries) = fs::read_dir(apps) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.file_name().and_then(|n| n.to_str()) == Some(DESKTOP_ID) {
            continue;
        }
        if path.extension().and_then(|e| e.to_str()) != Some("desktop") {
            continue;
        }
        let Ok(text) = fs::read_to_string(&path) else { continue };
        let ours = text.lines().any(|line| {
            matches!(
                line,
                "Name=kfiles" | "Name=kfile" | "Name=Files" | "StartupWMClass=kfiles" | "StartupWMClass=kfile"
            )
        });
        if ours {
            let _ = fs::remove_file(&path);
        }
    }
}

pub fn current_default_file_manager() -> Option<String> {
    if fsops::has_tool("xdg-mime") {
        let out = Command::new("xdg-mime").args(["query", "default", "inode/directory"]).output().ok()?;
        if out.status.success() {
            let name = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !name.is_empty() {
                return Some(name);
            }
        }
    }
    mimeapps_default()
}

fn mimeapps_default() -> Option<String> {
    let raw = fs::read_to_string(config_home().join("mimeapps.list")).ok()?;
    let mut in_default = false;
    for line in raw.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_default = line == "[Default Applications]";
        } else if in_default {
            if let Some(v) = line.strip_prefix("inode/directory=") {
                return v.split(';').next().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
            }
        }
    }
    None
}

pub fn is_default_file_manager() -> bool {
    matches!(current_default_file_manager().as_deref(), Some(DESKTOP_ID | "kfiles" | "kfile"))
}

fn previous_default_path() -> PathBuf {
    fsops::config_dir().join("previous-file-manager")
}

fn write_mime_default(desktop: &str) -> Result<(), String> {
    if fsops::has_tool("xdg-mime") {
        let out = Command::new("xdg-mime")
            .args(["default", desktop, "inode/directory"])
            .output()
            .map_err(|e| e.to_string())?;
        if out.status.success() {
            return Ok(());
        }
    }
    let path = config_home().join("mimeapps.list");
    let raw = fs::read_to_string(&path).unwrap_or_else(|_| "[Default Applications]\n".into());
    let _ = fs::create_dir_all(config_home());
    fs::write(&path, upsert_mime_default(&raw, desktop)).map_err(|e| e.to_string())
}

pub fn upsert_mime_default(raw: &str, desktop: &str) -> String {
    let mut out = String::new();
    let mut in_default = false;
    let mut saw_default = false;
    let mut wrote = false;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            if in_default && !wrote {
                out.push_str(&format!("inode/directory={desktop}\n"));
                wrote = true;
            }
            in_default = trimmed == "[Default Applications]";
            if in_default {
                saw_default = true;
            }
            out.push_str(line);
            out.push('\n');
            continue;
        }
        if in_default && trimmed.starts_with("inode/directory=") {
            if !wrote {
                out.push_str(&format!("inode/directory={desktop}\n"));
                wrote = true;
            }
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    if in_default && !wrote {
        out.push_str(&format!("inode/directory={desktop}\n"));
        wrote = true;
    }
    if !saw_default {
        if !out.ends_with('\n') && !out.is_empty() {
            out.push('\n');
        }
        out.push_str("[Default Applications]\n");
        out.push_str(&format!("inode/directory={desktop}\n"));
    } else if !wrote {
        out.push_str(&format!("inode/directory={desktop}\n"));
    }
    out
}

pub fn set_as_default_file_manager() -> Result<(), String> {
    install_desktop_entry();
    if let Some(cur) = current_default_file_manager() {
        if cur != DESKTOP_ID {
            let _ = fs::create_dir_all(fsops::config_dir());
            let _ = fs::write(previous_default_path(), cur);
        }
    }
    write_mime_default(DESKTOP_ID)?;
    try_claim_file_manager1();
    Ok(())
}

pub fn restore_previous_file_manager() -> Result<(), String> {
    let previous = fs::read_to_string(previous_default_path())
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && s != DESKTOP_ID)
        .or_else(|| {
            ["org.kde.dolphin.desktop", "org.gnome.Nautilus.desktop", "nautilus.desktop"]
                .into_iter()
                .find(|id| desktop_id_exists(id))
                .map(str::to_string)
        });
    if let Some(prev) = previous {
        write_mime_default(&prev)?;
    }
    release_file_manager1();
    Ok(())
}

fn desktop_id_exists(id: &str) -> bool {
    let mut dirs = vec![data_home().join("applications")];
    let extra = std::env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".into());
    dirs.extend(extra.split(':').filter(|s| !s.is_empty()).map(|d| PathBuf::from(d).join("applications")));
    dirs.into_iter().any(|d| d.join(id).is_file())
}

pub fn sync_default_file_manager(want: bool) {
    if want {
        let _ = set_as_default_file_manager();
    } else if is_default_file_manager() {
        let _ = restore_previous_file_manager();
    }
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

fn rfc3339_now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// Insert or refresh one bookmark in a recently-used.xbel document.
pub fn upsert_xbel(raw: &str, href: &str, mime: &str, stamp: &str) -> String {
    let href_esc = xml_escape(href);
    let bookmark = format!(
        "  <bookmark href=\"{href_esc}\" added=\"{stamp}\" modified=\"{stamp}\" visited=\"{stamp}\">\n\
         \x20   <info>\n\
         \x20     <metadata owner=\"http://freedesktop.org\">\n\
         \x20       <mime:mime-type type=\"{}\"/>\n\
         \x20       <bookmark:applications>\n\
         \x20         <bookmark:application name=\"kfiles\" exec=\"&apos;kfiles %u&apos;\" modified=\"{stamp}\" count=\"1\"/>\n\
         \x20       </bookmark:applications>\n\
         \x20     </metadata>\n\
         \x20   </info>\n\
         \x20 </bookmark>\n",
        xml_escape(mime)
    );
    let stripped = strip_xbel_bookmark(raw, href);
    if let Some(at) = stripped.find("<xbel") {
        if let Some(gt) = stripped[at..].find('>') {
            let insert = at + gt + 1;
            let mut out = String::new();
            out.push_str(&stripped[..insert]);
            if !stripped[insert..].starts_with('\n') {
                out.push('\n');
            }
            out.push_str(&bookmark);
            out.push_str(stripped[insert..].trim_start_matches('\n'));
            if !out.ends_with('\n') {
                out.push('\n');
            }
            return out;
        }
    }
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <xbel version=\"1.0\"\n\
         \x20     xmlns:bookmark=\"http://www.freedesktop.org/standards/desktop-bookmarks\"\n\
         \x20     xmlns:mime=\"http://www.freedesktop.org/standards/shared-mime-info\">\n\
         {bookmark}</xbel>\n"
    )
}

fn strip_xbel_bookmark(raw: &str, href: &str) -> String {
    let needle = format!("href=\"{}\"", xml_escape(href));
    let mut out = String::new();
    let mut rest = raw;
    while let Some(start) = rest.find("<bookmark ") {
        out.push_str(&rest[..start]);
        let after = &rest[start..];
        let Some(end_rel) = after.find("</bookmark>") else {
            out.push_str(after);
            return out;
        };
        let end = end_rel + "</bookmark>".len();
        let block = &after[..end];
        if !block.contains(&needle) {
            out.push_str(block);
        }
        rest = after[end..].strip_prefix('\n').unwrap_or(&after[end..]);
    }
    out.push_str(rest);
    out
}

fn kde_recent_name(path: &Path) -> String {
    format!("kfiles-{:x}.desktop", md5::compute(path.to_string_lossy().as_bytes()))
}

/// Record a file in the shared GTK/GNOME recent list and KDE's RecentDocuments.
pub fn record_shared_recent(path: &Path) {
    if !path.is_file() {
        return;
    }
    let data = data_home();
    let _ = fs::create_dir_all(&data);
    let href = fsops::path_to_file_uri(path);
    let mime = mime_guess::from_path(path).first_raw().unwrap_or("application/octet-stream");
    let stamp = rfc3339_now();
    let xbel = data.join("recently-used.xbel");
    let raw = fs::read_to_string(&xbel).unwrap_or_default();
    let _ = fs::write(&xbel, upsert_xbel(&raw, &href, mime, &stamp));

    let recent = data.join("RecentDocuments");
    let _ = fs::create_dir_all(&recent);
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.display().to_string());
    let body = format!(
        "[Desktop Entry]\nEncoding=UTF-8\nName={name}\nType=Link\nURL[$e]={href}\nX-KDE-LastOpenedWith=kfiles\n"
    );
    let _ = fs::write(recent.join(kde_recent_name(path)), body);
    let _ = SystemTime::now().duration_since(UNIX_EPOCH);
}

pub fn gsettings(schema: &str, key: &str) -> Option<String> {
    if !fsops::has_tool("gsettings") {
        return None;
    }
    let out = Command::new("gsettings").args(["get", schema, key]).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let raw = String::from_utf8_lossy(&out.stdout);
    let value = raw.trim().trim_matches('\'').trim_matches('"').to_string();
    (!value.is_empty() && value != "nothing").then_some(value)
}

pub fn gnome_prefers_dark() -> Option<bool> {
    match gsettings("org.gnome.desktop.interface", "color-scheme").as_deref() {
        Some("prefer-dark") => Some(true),
        Some("prefer-light") => Some(false),
        Some("default") | None => {
            let theme = gsettings("org.gnome.desktop.interface", "gtk-theme")?;
            Some(theme.to_ascii_lowercase().contains("dark"))
        }
        _ => None,
    }
}

pub fn gnome_ui_font() -> Option<String> {
    let font = gsettings("org.gnome.desktop.interface", "font-name")?;
    font.split_whitespace().next().map(str::to_string)
}

pub fn gnome_icon_theme() -> Option<String> {
    gsettings("org.gnome.desktop.interface", "icon-theme")
}

pub fn gnome_single_click() -> Option<bool> {
    match gsettings("org.gnome.nautilus.preferences", "click-policy").as_deref() {
        Some("single") => Some(true),
        Some("double") => Some(false),
        _ => None,
    }
}

fn kde_terminal() -> Option<String> {
    let raw = fs::read_to_string(fsops::home_dir().join(".config/kdeglobals")).ok()?;
    let mut in_general = false;
    for line in raw.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_general = line == "[General]";
        } else if in_general {
            if let Some(v) = line.strip_prefix("TerminalApplication=") {
                let v = v.trim();
                if !v.is_empty() {
                    return Some(v.to_string());
                }
            }
        }
    }
    None
}

/// Preferred terminal from KDE, then GNOME, then xdg-terminal-exec.
pub fn preferred_terminal() -> Option<String> {
    kde_terminal()
        .or_else(|| gsettings("org.gnome.desktop.default-applications.terminal", "exec"))
        .or_else(|| fsops::has_tool("xdg-terminal-exec").then(|| "xdg-terminal-exec".into()))
}

pub fn terminal_args(bin: &str, dir: &Path) -> Vec<String> {
    let name = Path::new(bin).file_name().and_then(|n| n.to_str()).unwrap_or(bin);
    match name {
        "konsole" => vec!["--workdir".into(), dir.display().to_string()],
        "gnome-terminal" | "kgx" | "gnome-console" => vec![format!("--working-directory={}", dir.display())],
        "kitty" => vec!["--directory".into(), dir.display().to_string()],
        "alacritty" => vec!["--working-directory".into(), dir.display().to_string()],
        "wezterm" => vec!["start".into(), "--cwd".into(), dir.display().to_string()],
        "foot" => vec!["-D".into(), dir.display().to_string()],
        "xdg-terminal-exec" => vec![format!("--dir={}", dir.display())],
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uris_and_plain_paths_are_accepted() {
        let paths = uris_to_paths(&[
            "file:///tmp/a%20b".into(),
            "file://localhost/tmp/c".into(),
            "/tmp/d".into(),
            "relative".into(),
            "".into(),
        ]);
        assert_eq!(paths, vec![PathBuf::from("/tmp/a b"), PathBuf::from("/tmp/c"), PathBuf::from("/tmp/d")]);
    }

    #[test]
    fn xbel_upsert_replaces_the_same_href() {
        let first = upsert_xbel("", "file:///tmp/one.txt", "text/plain", "2026-01-01T00:00:00Z");
        assert!(first.contains("href=\"file:///tmp/one.txt\""));
        let second = upsert_xbel(&first, "file:///tmp/one.txt", "text/plain", "2026-01-02T00:00:00Z");
        assert_eq!(second.matches("href=\"file:///tmp/one.txt\"").count(), 1);
        assert!(second.contains("modified=\"2026-01-02T00:00:00Z\""));
        let third = upsert_xbel(&second, "file:///tmp/two.txt", "text/plain", "2026-01-03T00:00:00Z");
        assert!(third.contains("file:///tmp/one.txt") && third.contains("file:///tmp/two.txt"));
    }

    #[test]
    fn mimeapps_default_is_rewritten_in_place() {
        let raw = "[Added Associations]\ntext/plain=foo.desktop;\n\n[Default Applications]\ninode/directory=org.kde.dolphin.desktop\ntext/plain=bar.desktop\n";
        let next = upsert_mime_default(raw, "kfiles.desktop");
        assert!(next.contains("inode/directory=kfiles.desktop"));
        assert!(!next.contains("inode/directory=org.kde.dolphin.desktop"));
        assert!(next.contains("text/plain=bar.desktop"));
        let created = upsert_mime_default("[Added Associations]\n", "kfiles.desktop");
        assert!(created.contains("[Default Applications]"));
        assert!(created.contains("inode/directory=kfiles.desktop"));
    }

    #[test]
    fn desktop_entry_quotes_paths_with_spaces() {
        let text = desktop_entry_text(Path::new("/home/six/My Apps/Files.AppImage"));
        assert!(text.contains("Exec=\"/home/six/My Apps/Files.AppImage\" %U"));
        assert!(text.contains("MimeType=inode/directory;"));
        assert!(text.contains("Name=kfiles"));
        assert!(text.contains("Categories=System;FileManager;"));
    }

    #[test]
    fn duplicate_kfiles_launchers_are_removed() {
        let dir = std::env::temp_dir().join(format!("kfiles-launchers-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("kfiles.desktop"), "Name=kfiles\n").unwrap();
        fs::write(dir.join("kfile.desktop"), "Name=kfile\n").unwrap();
        fs::write(dir.join("files-x86_64-ver-1.desktop"), "Name=Files\nStartupWMClass=kfiles\n").unwrap();
        fs::write(dir.join("dolphin.desktop"), "Name=Dolphin\n").unwrap();
        remove_duplicate_launchers(&dir);
        assert!(dir.join("kfiles.desktop").exists());
        assert!(!dir.join("kfile.desktop").exists());
        assert!(!dir.join("files-x86_64-ver-1.desktop").exists());
        assert!(dir.join("dolphin.desktop").exists());
        let _ = fs::remove_dir_all(&dir);
    }
}
