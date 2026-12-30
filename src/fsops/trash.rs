use super::*;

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

/// Names of `.trashinfo` files already in Trash. One snapshot covers a whole batch.
pub(crate) struct TrashIndex {
    known: HashSet<PathBuf>,
}

impl TrashIndex {
    pub(crate) fn snapshot() -> Self {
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

pub(crate) fn displace_existing(path: &Path, displaced: &mut Vec<Displaced>, index: &mut TrashIndex) -> io::Result<()> {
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

pub(crate) fn trash_recording(path: &Path, index: &mut TrashIndex) -> Result<Option<Displaced>, String> {
    if !path_present(path) {
        return Ok(None);
    }
    let (original, canonical) = trash_paths(path);
    trash::delete(path).map_err(|e| e.to_string())?;
    let id = index.take_new(&canonical).or_else(|| index.take_new(&original)).ok_or_else(|| format!("Couldn't record the Trash entry for \"{}\"", path.display()))?;
    Ok(Some(Displaced::Trash { original, id }))
}

pub(crate) fn restore_one(item: &Displaced) -> Result<(), String> {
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
pub(crate) fn clear_replacement(path: &Path, index: &mut TrashIndex) -> Result<Option<Displaced>, String> {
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

pub(crate) fn restore_displaced(items: &[Displaced]) -> Result<(), String> {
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
pub(crate) fn restore_missing_displaced(items: &[Displaced]) -> Result<(), String> {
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
#[cfg(test)]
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
