//! Live refresh: watches the folders that are on screen with inotify (via `notify`) and reports
//! which of them changed, so listings update without pressing F5.

use std::{
    collections::{HashMap, HashSet},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

fn dir_id(path: &Path) -> Option<(u64, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    meta.is_dir().then_some((meta.dev(), meta.ino()))
}

use notify::{EventKind, RecursiveMode, Watcher};

pub struct FsWatch {
    watcher: notify::RecommendedWatcher,
    /// Path -> (recursive, device, inode). Search uses a recursive watch so nested edits refresh results.
    watched: HashMap<PathBuf, (bool, u64, u64)>,
    dirty: Arc<Mutex<HashSet<PathBuf>>>,
    /// Folders inotify reported as removed. Recreating them can reuse the same inode.
    stale: Arc<Mutex<HashSet<PathBuf>>>,
}

impl FsWatch {
    pub fn new() -> Option<Self> {
        let dirty: Arc<Mutex<HashSet<PathBuf>>> = Arc::default();
        let stale: Arc<Mutex<HashSet<PathBuf>>> = Arc::default();
        let sink = dirty.clone();
        let gone = stale.clone();
        let watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
            let Ok(ev) = res else { return };
            // Merely reading or opening a file is not a change.
            if matches!(ev.kind, EventKind::Access(_)) {
                return;
            }
            if matches!(ev.kind, EventKind::Remove(_)) {
                if let Ok(mut s) = gone.lock() {
                    for p in &ev.paths {
                        s.insert(p.clone());
                    }
                }
            }
            if let Ok(mut d) = sink.lock() {
                for p in ev.paths {
                    if let Some(parent) = p.parent() {
                        d.insert(parent.to_path_buf());
                    }
                    d.insert(p);
                }
            }
        })
        .ok()?;
        Some(Self { watcher, watched: HashMap::new(), dirty, stale })
    }

    /// Makes the watched set exactly `want` (non-recursive).
    #[cfg(test)]
    pub fn set_paths(&mut self, want: HashSet<PathBuf>) {
        self.set_watches(want.into_iter().map(|p| (p, false)).collect());
    }

    /// Watches each path, optionally including subfolders.
    pub fn set_watches(&mut self, want: HashMap<PathBuf, bool>) {
        let removed = self.stale.lock().map(|mut s| std::mem::take(&mut *s)).unwrap_or_default();
        let stale: Vec<PathBuf> = self.watched.keys().filter(|p| !want.contains_key(*p)).cloned().collect();
        for p in stale {
            let _ = self.watcher.unwatch(&p);
            self.watched.remove(&p);
        }
        for (p, recursive) in want {
            let mode = if recursive { RecursiveMode::Recursive } else { RecursiveMode::NonRecursive };
            let Some((dev, ino)) = dir_id(&p) else {
                if self.watched.remove(&p).is_some() {
                    let _ = self.watcher.unwatch(&p);
                }
                continue;
            };
            let dropped = removed.contains(&p);
            match self.watched.get(&p).copied() {
                Some((was, was_dev, was_ino)) if !dropped && was == recursive && was_dev == dev && was_ino == ino => {}
                Some(_) => {
                    let _ = self.watcher.unwatch(&p);
                    if self.watcher.watch(&p, mode).is_ok() {
                        self.watched.insert(p, (recursive, dev, ino));
                    } else {
                        self.watched.remove(&p);
                    }
                }
                None => {
                    if self.watcher.watch(&p, mode).is_ok() {
                        self.watched.insert(p, (recursive, dev, ino));
                    }
                }
            }
        }
    }

    pub fn take_dirty(&self) -> HashSet<PathBuf> {
        self.dirty.lock().map(|mut d| std::mem::take(&mut *d)).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{collections::HashSet, fs, time::Duration};

    #[test]
    fn reports_changes_in_watched_folders_only() {
        let d = std::env::temp_dir().join(format!("kfiles-watch-{}", std::process::id()));
        let other = d.join("other");
        fs::create_dir_all(&other).unwrap();
        let mut w = FsWatch::new().expect("inotify available");
        w.set_paths([d.clone()].into_iter().collect());
        std::thread::sleep(Duration::from_millis(100));
        fs::write(d.join("new.txt"), "x").unwrap();
        let mut seen = HashSet::new();
        for _ in 0..40 {
            seen.extend(w.take_dirty());
            if seen.contains(&d) {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(seen.contains(&d), "creating a file must mark its folder dirty: {seen:?}");
        // Unwatched folder: no events
        w.set_paths([d.clone()].into_iter().collect());
        w.take_dirty();
        fs::write(other.join("quiet.txt"), "x").unwrap();
        std::thread::sleep(Duration::from_millis(300));
        assert!(!w.take_dirty().contains(&other));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn recursive_watch_sees_nested_edits() {
        let d = std::env::temp_dir().join(format!("kfiles-watch-rec-{}", std::process::id()));
        let nested = d.join("sub");
        fs::create_dir_all(&nested).unwrap();
        let mut w = FsWatch::new().expect("inotify available");
        w.set_watches([(d.clone(), true)].into_iter().collect());
        std::thread::sleep(Duration::from_millis(100));
        fs::write(nested.join("hit.txt"), "x").unwrap();
        let mut seen = HashSet::new();
        for _ in 0..40 {
            seen.extend(w.take_dirty());
            if seen.contains(&nested) || seen.contains(&nested.join("hit.txt")) {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(
            seen.contains(&nested) || seen.contains(&nested.join("hit.txt")),
            "nested edits must mark a recursive watch dirty: {seen:?}"
        );
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn recreated_folder_is_watched_again() {
        let d = std::env::temp_dir().join(format!("kfiles-watch-recreate-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        let mut w = FsWatch::new().expect("inotify available");
        w.set_paths([d.clone()].into_iter().collect());
        std::thread::sleep(Duration::from_millis(100));
        w.take_dirty();
        fs::remove_dir_all(&d).unwrap();
        let mut seen = HashSet::new();
        for _ in 0..40 {
            seen.extend(w.take_dirty());
            if seen.contains(&d) {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(seen.contains(&d), "removing a watched folder must be reported: {seen:?}");
        fs::create_dir_all(&d).unwrap();
        w.set_paths([d.clone()].into_iter().collect());
        std::thread::sleep(Duration::from_millis(100));
        w.take_dirty();
        fs::write(d.join("again.txt"), "x").unwrap();
        let mut seen = HashSet::new();
        for _ in 0..40 {
            seen.extend(w.take_dirty());
            if seen.contains(&d) {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(seen.contains(&d), "a recreated folder must be watched again: {seen:?}");
        let _ = fs::remove_dir_all(&d);
    }
}
