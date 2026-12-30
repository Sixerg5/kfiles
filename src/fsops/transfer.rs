use super::*;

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
    pub(crate) fn original(&self) -> &Path {
        match self {
            Displaced::Trash { original, .. } => original,
            Displaced::Aside { original, .. } => original,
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

fn journal_io(err: String) -> io::Error {
    io::Error::other(err)
}

fn journal_created(prog: &OpProgress, path: &Path) -> io::Result<()> {
    let mut slot = prog.journal.lock().map_err(|_| io::Error::other("journal lock"))?;
    if let Some(journal) = slot.as_mut() {
        journal.note_created(path).map_err(journal_io)?;
    }
    Ok(())
}

fn journal_moved(prog: &OpProgress, src: &Path, dst: &Path) -> io::Result<()> {
    let mut slot = prog.journal.lock().map_err(|_| io::Error::other("journal lock"))?;
    if let Some(journal) = slot.as_mut() {
        journal.note_moved(src, dst).map_err(journal_io)?;
    }
    Ok(())
}

fn journal_displaced(prog: &OpProgress, items: &[Displaced]) -> io::Result<()> {
    let pairs = displaced_locations(items);
    if pairs.is_empty() {
        return Ok(());
    }
    let mut slot = prog.journal.lock().map_err(|_| io::Error::other("journal lock"))?;
    if let Some(journal) = slot.as_mut() {
        journal.note_displaced(&pairs).map_err(journal_io)?;
    }
    Ok(())
}

fn displace_and_journal(path: &Path, displaced: &mut Vec<Displaced>, index: &mut TrashIndex, prog: &OpProgress) -> io::Result<()> {
    let before = displaced.len();
    displace_existing(path, displaced, index)?;
    journal_displaced(prog, &displaced[before..])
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

pub(crate) fn copy_file_chunked(src: &Path, dst: &Path, prog: &OpProgress) -> io::Result<()> {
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
            displace_and_journal(dst, displaced, index, prog)?;
        }
        std::os::unix::fs::symlink(fs::read_link(src)?, dst)?;
        if !dst_existed {
            created.push(dst.to_path_buf());
            journal_created(prog, dst)?;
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
                    displace_and_journal(dst, displaced, index, prog)?;
                } else {
                    remove_all(dst)?;
                }
                fs::create_dir(dst)?;
            }
            Err(_) => fs::create_dir(dst)?,
        }
        if !merging {
            journal_created(prog, dst)?;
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
        displace_and_journal(dst, displaced, index, prog)?;
    }
    copy_file_chunked(src, dst, prog)?;
    if !dst_existed {
        created.push(dst.to_path_buf());
        journal_created(prog, dst)?;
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
                Some(Conflict::Replace) => displace_and_journal(&child_dst, displaced, index, prog)?,
                Some(_) => {
                    return Err(io::Error::new(io::ErrorKind::AlreadyExists, "destination exists"));
                }
            }
        }
        let mut created = Vec::new();
        move_one(&child_src, &child_dst, prog, displaced, &mut created, index)?;
        journal_moved(prog, &child_src, &child_dst)?;
        for path in &created {
            journal_created(prog, path)?;
        }
        moved.push((child_src, child_dst));
    }
    if fs::read_dir(src)?.next().is_none() {
        fs::remove_dir(src)?;
    }
    Ok(())
}

pub(crate) fn move_with(src: &Path, dst: &Path, policy: Conflict, prog: &OpProgress, displaced: &mut Vec<Displaced>, moved: &mut Vec<(PathBuf, PathBuf)>, index: &mut TrashIndex) -> io::Result<()> {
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
        displace_and_journal(dst, displaced, index, prog)?;
        dst_exists = false;
    }
    let mut created = Vec::new();
    if dst_exists {
        copy_with(src, dst, policy, prog, displaced, &mut created, index)?;
        remove_all(src)?;
    } else {
        move_one(src, dst, prog, displaced, &mut created, index)?;
    }
    journal_moved(prog, src, dst)?;
    for path in &created {
        journal_created(prog, path)?;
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
