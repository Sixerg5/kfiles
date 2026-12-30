use super::*;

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
    CreatedMany(Vec<PathBuf>),
    CreatedManyBack { paths: Vec<PathBuf>, trashed: Vec<Displaced> },
    /// New folder plus the items moved into it, undone as one step.
    NewFolderMoves { folder: PathBuf, pairs: Vec<(PathBuf, PathBuf)> },
    Trashed(Vec<PathBuf>),
    Renames(Vec<(PathBuf, PathBuf)>),
}

pub fn created_links_undo(created: Vec<PathBuf>) -> Undo {
    if created.len() == 1 {
        Undo::Created(created.into_iter().next().unwrap())
    } else {
        Undo::CreatedMany(created)
    }
}

pub fn folder_with_selection_undo(folder: PathBuf, pairs: Vec<(PathBuf, PathBuf)>) -> Undo {
    if pairs.is_empty() {
        Undo::Created(folder)
    } else {
        Undo::NewFolderMoves { folder, pairs }
    }
}

fn undo_created_many(paths: &[PathBuf]) -> Result<Vec<Displaced>, String> {
    let mut trashed = Vec::new();
    let mut index = TrashIndex::snapshot();
    for path in paths.iter().rev() {
        if let Some(entry) = trash_recording(path, &mut index)? {
            trashed.push(entry);
        }
    }
    if trashed.is_empty() {
        return Err("Couldn't find the created items".into());
    }
    Ok(trashed)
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
        Undo::CreatedMany(paths) => {
            restore_from_trash(&paths)?;
            Ok((Undo::CreatedMany(paths), "Redid create".into()))
        }
        Undo::CreatedManyBack { paths, trashed } => {
            restore_recorded(&trashed)?;
            Ok((Undo::CreatedMany(paths), "Redid create".into()))
        }
        Undo::NewFolderMoves { folder, pairs } => {
            fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
            for (src, dst) in &pairs {
                if path_present(dst) {
                    return Err(format!("\"{}\" already exists", dst.display()));
                }
                move_path(src, dst).map_err(|e| e.to_string())?;
            }
            Ok((Undo::NewFolderMoves { folder, pairs }, "Redid move".into()))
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
        Undo::CreatedMany(paths) => {
            let trashed = undo_created_many(&paths)?;
            Ok((Undo::CreatedManyBack { paths, trashed }, "Undid create".into()))
        }
        Undo::CreatedManyBack { paths, trashed } => {
            let trashed_now = undo_created_many(&paths)?;
            let trashed = if trashed_now.is_empty() { trashed } else { trashed_now };
            Ok((Undo::CreatedManyBack { paths, trashed }, "Undid create".into()))
        }
        Undo::NewFolderMoves { folder, pairs } => {
            undo_move(&pairs, &[])?;
            if path_present(&folder) {
                let mut index = TrashIndex::snapshot();
                trash_recording(&folder, &mut index)?;
            }
            Ok((Undo::NewFolderMoves { folder, pairs }, "Undid move".into()))
        }
        Undo::Trashed(paths) => {
            restore_from_trash(&paths)?;
            Ok((Undo::Trashed(paths), "Restored from Trash".into()))
        }
    }
}
