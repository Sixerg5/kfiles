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
                crate::fsops::mime_for(path)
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

/// Split a Desktop Entry Exec line into arguments. Quotes follow the spec:
/// spaces separate arguments, double quotes group them, and `\"`, `` \` ``, `\$` and `\\`
/// are the escapes inside quotes.
fn split_exec(exec: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quote = false;
    let mut has = false;
    let mut chars = exec.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                in_quote = !in_quote;
                has = true;
            }
            '\\' if in_quote => {
                has = true;
                match chars.next() {
                    Some(n @ ('"' | '`' | '$' | '\\')) => cur.push(n),
                    Some(n) => {
                        cur.push('\\');
                        cur.push(n);
                    }
                    None => cur.push('\\'),
                }
            }
            c if c.is_whitespace() && !in_quote => {
                if has || !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                    has = false;
                }
            }
            c => {
                has = true;
                cur.push(c);
            }
        }
    }
    if has || !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn token_has_field_code(token: &str) -> bool {
    let mut chars = token.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '%' {
            continue;
        }
        match chars.next() {
            Some('%') => {}
            Some('f' | 'F' | 'u' | 'U' | 'd' | 'D' | 'n' | 'N' | 'i' | 'c' | 'k' | 'v' | 'm') => return true,
            _ => {}
        }
    }
    false
}

/// Expand field codes in one left-to-right pass. Text that came from a filename is
/// copied through as-is, so a name containing `%f` or `$(...)` cannot start another expansion.
fn expand_token(token: &str, paths: &[PathBuf]) -> Vec<String> {
    if token == "%F" || token == "%U" {
        return paths.iter().map(|p| path_text(p)).collect();
    }
    let first = paths.first();
    let mut out = String::new();
    let mut chars = token.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('%') => out.push('%'),
            Some('f') | Some('u') => {
                if let Some(path) = first {
                    out.push_str(&path_text(path));
                }
            }
            Some('F') | Some('U') => {
                // The spec wants these as their own argument. Keep the first path if a
                // menu still embeds them, without re-reading the inserted text.
                if let Some(path) = first {
                    out.push_str(&path_text(path));
                }
            }
            Some('d') | Some('D') => {
                if let Some(dir) = first.and_then(|p| p.parent()) {
                    out.push_str(&path_text(dir));
                }
            }
            Some('n') | Some('N') => {
                if let Some(name) = first.and_then(|p| p.file_name()) {
                    out.push_str(&name.to_string_lossy());
                }
            }
            Some('i' | 'c' | 'k' | 'v' | 'm') => {}
            Some(other) => {
                out.push('%');
                out.push(other);
            }
            None => out.push('%'),
        }
    }
    vec![out]
}

/// Program and arguments for a service-menu Exec line. No shell is involved.
pub fn exec_argv(exec: &str, paths: &[PathBuf]) -> Option<(String, Vec<String>)> {
    let tokens = split_exec(exec);
    let (bin, rest) = tokens.split_first()?;
    if bin.is_empty() {
        return None;
    }
    let mut args = Vec::new();
    let mut used = false;
    for token in rest {
        if token_has_field_code(token) {
            used = true;
        }
        args.extend(expand_token(token, paths));
    }
    if !used {
        args.extend(paths.iter().map(|p| path_text(p)));
    }
    Some((bin.clone(), args))
}

pub fn run(action: &ServiceAction, paths: &[PathBuf]) -> Result<(), String> {
    let Some((bin, args)) = exec_argv(&action.exec, paths) else {
        return Err(format!("Couldn't run {}", action.name));
    };
    Command::new(&bin)
        .args(args)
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

    #[test]
    fn service_menu_exec_never_runs_filename_contents() {
        let dir = std::env::temp_dir().join(format!("kfiles-svc-exec-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let marker = dir.join("pwned");
        let odd = dir.join("evil$(touch pwned).txt");
        let coded = dir.join("has%fcode.txt");
        fs::write(&odd, "one").unwrap();
        fs::write(&coded, "two").unwrap();
        let record = dir.join("record.sh");
        let out = dir.join("args.txt");
        fs::write(
            &record,
            format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\n", out.display()),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = fs::metadata(&record).unwrap().permissions();
            perms.set_mode(0o755);
            fs::set_permissions(&record, perms).unwrap();
        }

        let unquoted = format!("{} %f", record.display());
        let quoted = format!("{} \"%f\"", record.display());
        for exec in [&unquoted, &quoted] {
            let _ = fs::remove_file(&out);
            let (bin, args) = exec_argv(exec, std::slice::from_ref(&odd)).unwrap();
            assert_eq!(bin, record.to_string_lossy());
            assert_eq!(args, vec![odd.to_string_lossy().into_owned()]);
            run(
                &ServiceAction {
                    name: "Record".into(),
                    icon: String::new(),
                    exec: exec.clone(),
                    mimes: Vec::new(),
                },
                std::slice::from_ref(&odd),
            )
            .unwrap();
            for _ in 0..50 {
                if out.is_file() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            let recorded = fs::read_to_string(&out).unwrap();
            assert_eq!(recorded.trim(), odd.to_string_lossy());
            assert!(!marker.exists(), "filename contents must not run for {exec}");
            assert!(!Path::new("pwned").exists(), "filename contents must not run for {exec}");
        }

        let coded_exec = format!("{} \"%f\"", record.display());
        let (bin, args) = exec_argv(&coded_exec, std::slice::from_ref(&coded)).unwrap();
        assert_eq!(bin, record.to_string_lossy());
        assert_eq!(args, vec![coded.to_string_lossy().into_owned()]);
        let _ = fs::remove_file(&out);
        run(
            &ServiceAction {
                name: "Record".into(),
                icon: String::new(),
                exec: coded_exec,
                mimes: Vec::new(),
            },
            std::slice::from_ref(&coded),
        )
        .unwrap();
        for _ in 0..50 {
            if out.is_file() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let recorded = fs::read_to_string(&out).unwrap();
        assert_eq!(recorded.trim(), coded.to_string_lossy());
        let _ = fs::remove_dir_all(&dir);
    }
}
