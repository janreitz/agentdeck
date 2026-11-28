//! Working-tree state per session checkout, polled in a background thread so a
//! slow `git status` (big repo, cold cache) never stalls the UI.
//!
//! Ahead/behind is relative to the last fetch: nothing here touches the network.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const INTERVAL: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, Default, PartialEq)]
pub struct GitState {
    /// HEAD commit; None before the first commit.
    pub oid: Option<String>,
    /// None when detached.
    pub branch: Option<String>,
    pub upstream: Option<String>,
    pub ahead: u32,
    pub behind: u32,
    /// Tracked files with staged or unstaged changes (incl. conflicts).
    pub changed: u32,
    pub untracked: u32,
}

impl GitState {
    /// The upstream's branch name on its remote (`origin/feat/x` → `feat/x`).
    pub fn remote_branch(&self) -> Option<&str> {
        self.upstream.as_deref()?.split_once('/').map(|(_, b)| b)
    }

    pub fn dirty(&self) -> bool {
        self.changed + self.untracked > 0
    }
}

/// Parses `git status --porcelain=v2 --branch`.
fn parse(out: &str) -> GitState {
    let mut s = GitState::default();
    for line in out.lines() {
        if let Some(o) = line.strip_prefix("# branch.oid ") {
            s.oid = (o != "(initial)").then(|| o.to_string());
        } else if let Some(h) = line.strip_prefix("# branch.head ") {
            s.branch = (h != "(detached)").then(|| h.to_string());
        } else if let Some(u) = line.strip_prefix("# branch.upstream ") {
            s.upstream = Some(u.to_string());
        } else if let Some(ab) = line.strip_prefix("# branch.ab ") {
            for part in ab.split_whitespace() {
                if let Some(a) = part.strip_prefix('+') {
                    s.ahead = a.parse().unwrap_or(0);
                } else if let Some(b) = part.strip_prefix('-') {
                    s.behind = b.parse().unwrap_or(0);
                }
            }
        } else if line.starts_with("1 ") || line.starts_with("2 ") || line.starts_with("u ") {
            s.changed += 1;
        } else if line.starts_with("? ") {
            s.untracked += 1;
        }
    }
    s
}

pub fn status(dir: &Path) -> Option<GitState> {
    if !dir.is_dir() {
        return None; // worktree removed after the session ended
    }
    let o = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["status", "--porcelain=v2", "--branch", "--untracked-files=normal"])
        // don't take index.lock just to refresh stat info: agents may be committing
        .env("GIT_OPTIONAL_LOCKS", "0")
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    Some(parse(&String::from_utf8_lossy(&o.stdout)))
}

#[derive(Clone, Default)]
pub struct GitWatcher {
    wanted: Arc<Mutex<Vec<PathBuf>>>,
    results: Arc<Mutex<HashMap<PathBuf, GitState>>>,
}

impl GitWatcher {
    pub fn spawn() -> Self {
        let w = Self::default();
        let bg = w.clone();
        std::thread::spawn(move || loop {
            let dirs = bg.wanted.lock().unwrap().clone();
            if dirs.is_empty() {
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
            for d in dirs {
                let st = status(&d);
                let mut r = bg.results.lock().unwrap();
                match st {
                    Some(st) => r.insert(d, st),
                    None => r.remove(&d),
                };
            }
            std::thread::sleep(INTERVAL);
        });
        w
    }

    /// Checkouts to keep polling (the ones currently in the tree).
    pub fn watch(&self, mut dirs: Vec<PathBuf>) {
        dirs.sort();
        dirs.dedup();
        *self.wanted.lock().unwrap() = dirs;
    }

    pub fn get(&self, dir: &Path) -> Option<GitState> {
        self.results.lock().unwrap().get(dir).cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_porcelain_v2() {
        let out = "# branch.oid abc\n# branch.head feat/x\n# branch.upstream origin/feat/x\n# branch.ab +2 -1\n\
                   1 .M N... 100644 100644 100644 a b src/main.rs\n\
                   2 R. N... 100644 100644 100644 a b R100 new.rs\told.rs\n\
                   ? notes.txt\n";
        let s = parse(out);
        assert_eq!(s.oid.as_deref(), Some("abc"));
        assert_eq!(s.branch.as_deref(), Some("feat/x"));
        assert_eq!(s.upstream.as_deref(), Some("origin/feat/x"));
        assert_eq!((s.ahead, s.behind, s.changed, s.untracked), (2, 1, 2, 1));
    }

    #[test]
    fn no_upstream_and_detached() {
        let s = parse("# branch.oid abc\n# branch.head (detached)\n");
        assert_eq!(s.branch, None);
        assert_eq!(s.upstream, None);
        assert!(!s.dirty());
    }
}
