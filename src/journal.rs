//! Crash-safe record of a copy or move. Each finished file is appended, so a quit
//! or crash can resume the rest or roll the finished files back.

use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
};

use crate::fsops::{self, Conflict};

#[derive(Clone, Debug)]
pub struct Journal {
    pub path: PathBuf,
    pub cut: bool,
    pub dest: PathBuf,
    pub policy: Conflict,
    pub verify: bool,
    pub items: Vec<PathBuf>,
    pub done: Vec<(PathBuf, PathBuf)>,
    pub moved: Vec<(PathBuf, PathBuf)>,
    pub created: Vec<PathBuf>,
    pub displaced: Vec<(PathBuf, PathBuf)>,
    pub finished: bool,
}

fn journal_dir() -> PathBuf {
    fsops::cache_dir().join("journals")
}

fn enc(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "\\\\").replace('\t', "\\t").replace('\n', "\\n")
}

fn dec(raw: &str) -> PathBuf {
    let mut out = String::new();
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('t') => out.push('\t'),
            Some('n') => out.push('\n'),
            Some('\\') => out.push('\\'),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    PathBuf::from(out)
}

fn policy_name(policy: Conflict) -> &'static str {
    match policy {
        Conflict::KeepBoth => "keep",
        Conflict::Replace => "replace",
        Conflict::Skip => "skip",
        Conflict::Newer => "newer",
    }
}

fn parse_policy(raw: &str) -> Conflict {
    match raw {
        "replace" => Conflict::Replace,
        "skip" => Conflict::Skip,
        "newer" => Conflict::Newer,
        _ => Conflict::KeepBoth,
    }
}

impl Journal {
    pub fn start(items: &[PathBuf], dest: &Path, cut: bool, policy: Conflict, verify: bool) -> Result<Self, String> {
        let dir = journal_dir();
        fs::create_dir_all(&dir).map_err(|e| format!("Couldn't create the journal folder: {e}"))?;
        let id = format!(
            "{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
        );
        let journal = Self {
            path: dir.join(format!("{id}.journal")),
            cut,
            dest: dest.to_path_buf(),
            policy,
            verify,
            items: items.to_vec(),
            done: Vec::new(),
            moved: Vec::new(),
            created: Vec::new(),
            displaced: Vec::new(),
            finished: false,
        };
        journal.rewrite()?;
        Ok(journal)
    }

    pub fn record_item(&mut self, src: &Path, dst: &Path, moved: &[(PathBuf, PathBuf)], created: &[PathBuf], displaced: &[(PathBuf, PathBuf)]) -> Result<(), String> {
        self.done.push((src.to_path_buf(), dst.to_path_buf()));
        self.moved.extend(moved.iter().cloned());
        self.created.extend(created.iter().cloned());
        self.displaced.extend(displaced.iter().cloned());
        self.rewrite()
    }

    pub fn finish(&mut self) -> Result<(), String> {
        self.finished = true;
        self.rewrite()
    }

    pub fn remaining(&self) -> Vec<PathBuf> {
        self.items.iter().filter(|src| !self.done.iter().any(|(done, _)| done == *src)).cloned().collect()
    }

    fn rewrite(&self) -> Result<(), String> {
        let mut body = String::new();
        body.push_str(&format!("cut={}\n", self.cut as u8));
        body.push_str(&format!("dest={}\n", enc(&self.dest)));
        body.push_str(&format!("policy={}\n", policy_name(self.policy)));
        body.push_str(&format!("verify={}\n", self.verify as u8));
        body.push_str(&format!("status={}\n", if self.finished { "done" } else { "running" }));
        for item in &self.items {
            body.push_str(&format!("item={}\n", enc(item)));
        }
        for (src, dst) in &self.done {
            body.push_str(&format!("done={}\t{}\n", enc(src), enc(dst)));
        }
        for (src, dst) in &self.moved {
            body.push_str(&format!("moved={}\t{}\n", enc(src), enc(dst)));
        }
        for path in &self.created {
            body.push_str(&format!("created={}\n", enc(path)));
        }
        for (original, backup) in &self.displaced {
            body.push_str(&format!("displaced={}\t{}\n", enc(original), enc(backup)));
        }
        let tmp = self.path.with_extension("tmp");
        fs::write(&tmp, body).map_err(|e| format!("Couldn't write the transfer journal: {e}"))?;
        fs::rename(&tmp, &self.path).map_err(|e| format!("Couldn't save the transfer journal: {e}"))?;
        if let Ok(mut file) = OpenOptions::new().append(true).open(&self.path) {
            file.flush().map_err(|e| format!("Couldn't flush the transfer journal: {e}"))?;
        }
        Ok(())
    }

    pub fn load(path: &Path) -> Option<Self> {
        let raw = fs::read_to_string(path).ok()?;
        let mut journal = Self {
            path: path.to_path_buf(),
            cut: false,
            dest: PathBuf::new(),
            policy: Conflict::KeepBoth,
            verify: false,
            items: Vec::new(),
            done: Vec::new(),
            moved: Vec::new(),
            created: Vec::new(),
            displaced: Vec::new(),
            finished: false,
        };
        for line in raw.lines() {
            let Some((key, value)) = line.split_once('=') else { continue };
            match key {
                "cut" => journal.cut = value == "1",
                "dest" => journal.dest = dec(value),
                "policy" => journal.policy = parse_policy(value),
                "verify" => journal.verify = value == "1",
                "status" => journal.finished = value == "done",
                "item" => journal.items.push(dec(value)),
                "done" => {
                    if let Some((src, dst)) = value.split_once('\t') {
                        journal.done.push((dec(src), dec(dst)));
                    }
                }
                "moved" => {
                    if let Some((src, dst)) = value.split_once('\t') {
                        journal.moved.push((dec(src), dec(dst)));
                    }
                }
                "created" => journal.created.push(dec(value)),
                "displaced" => {
                    if let Some((original, backup)) = value.split_once('\t') {
                        journal.displaced.push((dec(original), dec(backup)));
                    }
                }
                _ => {}
            }
        }
        (!journal.dest.as_os_str().is_empty()).then_some(journal)
    }

    /// Puts finished moves back and trashes files this transfer created.
    pub fn rollback(&self) -> Result<(), String> {
        if self.cut {
            let pairs = if self.moved.is_empty() { self.done.clone() } else { self.moved.clone() };
            for (src, dst) in pairs.iter().rev() {
                if fsops::path_present(src) || !fsops::path_present(dst) {
                    continue;
                }
                if let Some(parent) = src.parent() {
                    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                }
                fs::rename(dst, src).or_else(|_| {
                    fs::copy(dst, src).map(|_| ()).and_then(|_| fs::remove_file(dst))
                }).map_err(|e| e.to_string())?;
            }
        } else {
            for (original, _) in &self.displaced {
                if fsops::path_present(original) {
                    trash::delete(original).or_else(|_| fsops::remove_all(original).map_err(|e| e.to_string()))?;
                }
            }
            let mut created = self.created.clone();
            created.sort_by_key(|p| std::cmp::Reverse(p.components().count()));
            for path in created {
                if fsops::path_present(&path) {
                    trash::delete(&path).or_else(|_| fsops::remove_all(&path).map_err(|e| e.to_string()))?;
                }
            }
        }
        fsops::restore_journal_displaced(&self.displaced)?;
        fs::remove_file(&self.path).map_err(|e| format!("Couldn't remove the finished journal: {e}"))?;
        Ok(())
    }
}

pub fn unfinished() -> Vec<Journal> {
    let Ok(entries) = fs::read_dir(journal_dir()) else { return Vec::new() };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("journal") {
            continue;
        }
        if let Some(journal) = Journal::load(&path) {
            if !journal.finished {
                out.push(journal);
            }
        }
    }
    out
}

pub fn discard(path: &Path) {
    let _ = fs::remove_file(path);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn journal_roundtrip_keeps_finished_pairs() {
        let dir = std::env::temp_dir().join(format!("kfiles-journal-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let src = dir.join("a.txt");
        let dst = dir.join("b.txt");
        let mut journal = Journal {
            path: dir.join("t.journal"),
            cut: true,
            dest: dir.clone(),
            policy: Conflict::Replace,
            verify: true,
            items: vec![src.clone()],
            done: Vec::new(),
            moved: Vec::new(),
            created: Vec::new(),
            displaced: Vec::new(),
            finished: false,
        };
        journal.record_item(&src, &dst, &[(src.clone(), dst.clone())], &[], &[]).unwrap();
        let loaded = Journal::load(&journal.path).unwrap();
        assert!(loaded.cut && loaded.verify);
        assert_eq!(loaded.done, vec![(src, dst)]);
        assert!(loaded.remaining().is_empty());
        let _ = fs::remove_dir_all(&dir);
    }
}
