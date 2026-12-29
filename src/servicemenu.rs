//! Custom context-menu actions, including KDE service menus.

use std::{
    fs,
    path::{Path, PathBuf},
};

use crate::cmd::Command;

#[derive(Clone, Debug)]
pub struct ServiceAction {
    pub name: String,
    pub icon: String,
    pub exec: String,
    pub mimes: Vec<String>,
}

fn data_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(home) = std::env::var_os("XDG_DATA_HOME") {
        dirs.push(PathBuf::from(home));
    } else if let Some(home) = std::env::var_os("HOME") {
        dirs.push(PathBuf::from(home).join(".local/share"));
    }
    let extra = std::env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".into());
    dirs.extend(extra.split(':').filter(|s| !s.is_empty()).map(PathBuf::from));
    dirs
}

fn menu_dirs() -> Vec<PathBuf> {
    let mut dirs = vec![crate::fsops::config_dir().join("servicemenus")];
    for base in data_dirs() {
        dirs.push(base.join("kio/servicemenus"));
        dirs.push(base.join("kservices5/ServiceMenus"));
    }
    dirs
}

fn desktop_value<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.lines().find_map(|line| line.strip_prefix(key).and_then(|rest| rest.strip_prefix('=')))
}

fn parse_menu(path: &Path) -> Vec<ServiceAction> {
    let Ok(text) = fs::read_to_string(path) else { return Vec::new() };
    let mimes = desktop_value(&text, "MimeType")
        .unwrap_or("")
        .split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect::<Vec<_>>();
    let actions = desktop_value(&text, "Actions").unwrap_or("");
    let mut out = Vec::new();
    if actions.trim().is_empty() {
        let name = desktop_value(&text, "Name").unwrap_or("").trim();
        let exec = desktop_value(&text, "Exec").unwrap_or("").trim();
        if !name.is_empty() && !exec.is_empty() {
            out.push(ServiceAction {
                name: name.to_string(),
                icon: desktop_value(&text, "Icon").unwrap_or("system-run").trim().to_string(),
                exec: exec.to_string(),
                mimes: mimes.clone(),
            });
        }
        return out;
    }
    for action in actions.split(';').map(str::trim).filter(|s| !s.is_empty()) {
        let header = format!("[Desktop Action {action}]");
        let Some(start) = text.find(&header) else { continue };
        let body = text[start + header.len()..].split("\n[").next().unwrap_or("");
        let name = desktop_value(body, "Name").unwrap_or(action).trim();
        let exec = desktop_value(body, "Exec").unwrap_or("").trim();
        if name.is_empty() || exec.is_empty() {
            continue;
        }
        out.push(ServiceAction {
            name: name.to_string(),
            icon: desktop_value(body, "Icon").unwrap_or("system-run").trim().to_string(),
            exec: exec.to_string(),
            mimes: mimes.clone(),
        });
    }
    out
}

fn mime_matches(pattern: &str, mime: &str, is_dir: bool) -> bool {
    if pattern == "all/all" || pattern == "application/octet-stream" {
        return true;
    }
    if pattern == "inode/directory" {
        return is_dir;
    }
    if pattern == "allfiles" {
        return !is_dir;
    }
    if let Some(prefix) = pattern.strip_suffix("/*") {
        return mime.starts_with(prefix) && mime.as_bytes().get(prefix.len()) == Some(&b'/');
    }
    pattern == mime
}

pub fn actions_for(paths: &[PathBuf]) -> Vec<ServiceAction> {
    if paths.is_empty() {
        return Vec::new();
    }
    let kinds: Vec<(String, bool)> = paths
        .iter()
        .map(|path| {
            let is_dir = path.is_dir();
            let mime = if is_dir {
                "inode/directory".into()
            } else {
                mime_guess::from_path(path).first_or_octet_stream().essence_str().to_string()
            };
            (mime, is_dir)
        })
        .collect();
    let mut seen = Vec::new();
    let mut out = Vec::new();
    for dir in menu_dirs() {
        let Ok(entries) = fs::read_dir(dir) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("desktop") {
                continue;
            }
            for action in parse_menu(&path) {
                if !seen.iter().any(|name| name == &action.name) 
                    && kinds.iter().all(|(mime, is_dir)| {
                        action.mimes.is_empty() || action.mimes.iter().any(|pattern| mime_matches(pattern, mime, *is_dir))
                    })
                {
                    seen.push(action.name.clone());
                    out.push(action);
                }
            }
        }
    }
    out
}

fn shell_quote(path: &Path) -> String {
    format!("'{}'", path.to_string_lossy().replace('\'', "'\\''"))
}

pub fn run(action: &ServiceAction, paths: &[PathBuf]) -> Result<(), String> {
    let files = paths.iter().map(|p| shell_quote(p)).collect::<Vec<_>>().join(" ");
    let first = paths.first().map(|p| shell_quote(p)).unwrap_or_default();
    let dir = paths
        .first()
        .and_then(|p| p.parent())
        .map(shell_quote)
        .unwrap_or_else(|| "''".into());
    let cmd = action
        .exec
        .replace("%F", &files)
        .replace("%f", &first)
        .replace("%U", &files)
        .replace("%u", &first)
        .replace("%D", &dir)
        .replace("%d", &dir);
    Command::new("sh")
        .args(["-c", &cmd])
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("Couldn't run {}: {e}", action.name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_menu_matches_mime_and_expands_paths() {
        assert!(mime_matches("text/*", "text/plain", false));
        assert!(!mime_matches("text/*", "image/png", false));
        assert!(mime_matches("inode/directory", "inode/directory", true));
        let dir = std::env::temp_dir().join(format!("kfiles-svc-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let desktop = dir.join("demo.desktop");
        fs::write(
            &desktop,
            "[Desktop Entry]\nMimeType=text/plain;\nActions=show;\n\n[Desktop Action show]\nName=Show\nExec=echo %f\n",
        )
        .unwrap();
        let actions = parse_menu(&desktop);
        assert_eq!(actions.len(), 1);
        assert_eq!(actions[0].name, "Show");
        let _ = fs::remove_dir_all(&dir);
    }
}
