//! Discovering sessions: live ones from `~/.claude/sessions/*.json`, recent
//! ones from transcript mtimes under `~/.claude/projects`.

use serde::Deserialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

pub fn claude_home() -> PathBuf {
    std::env::var_os("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".claude"))
}

/// `~/.claude/sessions/<pid>.json`, written by every running Claude Code process.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveSession {
    pub pid: u32,
    pub session_id: String,
    pub cwd: String,
    pub name: Option<String>,
    /// "busy" | "idle" | ...
    pub status: Option<String>,
    /// "interactive" | "background" | ...
    pub kind: Option<String>,
    /// "<session>:@<window>.%<pane>" when started inside tmux.
    pub tmux: Option<String>,
    pub started_at: Option<u64>,
    pub status_updated_at: Option<u64>,
}

impl LiveSession {
    pub fn tmux_pane(&self) -> Option<&str> {
        let t = self.tmux.as_deref()?;
        t.rfind('%').map(|i| &t[i..])
    }
}

/// Signal 0 checks the pid exists without signalling it. EPERM means it exists
/// but belongs to someone else.
pub fn pid_alive(pid: u32) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else { return false };
    if pid <= 0 {
        return false; // 0 and negatives address process groups
    }
    // SAFETY: signal 0 only checks for existence, nothing is delivered.
    let ok = unsafe { libc::kill(pid, 0) } == 0;
    ok || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

pub fn live_sessions(home: &Path) -> Vec<LiveSession> {
    let Ok(rd) = std::fs::read_dir(home.join("sessions")) else { return vec![] };
    rd.flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .filter_map(|e| std::fs::read_to_string(e.path()).ok())
        .filter_map(|s| serde_json::from_str::<LiveSession>(&s).ok())
        .filter(|s| pid_alive(s.pid))
        .collect()
}

pub struct TranscriptFile {
    pub session_id: String,
    pub path: PathBuf,
    pub mtime: SystemTime,
}

/// Top-level transcripts (not subagents) modified within `max_age`.
pub fn recent_transcripts(home: &Path, max_age: Duration) -> Vec<TranscriptFile> {
    let cutoff = SystemTime::now() - max_age;
    let mut out = vec![];
    let Ok(projects) = std::fs::read_dir(home.join("projects")) else { return out };
    for dir in projects.flatten() {
        let Ok(files) = std::fs::read_dir(dir.path()) else { continue };
        for f in files.flatten() {
            let p = f.path();
            if p.extension().is_none_or(|x| x != "jsonl") {
                continue;
            }
            let Ok(mtime) = f.metadata().and_then(|m| m.modified()) else { continue };
            if mtime < cutoff {
                continue;
            }
            let session_id = p.file_stem().unwrap().to_string_lossy().into_owned();
            out.push(TranscriptFile { session_id, path: p, mtime });
        }
    }
    out
}

/// Encoded project dir name for a cwd: every non-alphanumeric char becomes '-'.
pub fn transcript_path(home: &Path, cwd: &str, session_id: &str) -> PathBuf {
    let enc: String = cwd.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    home.join("projects").join(enc).join(format!("{session_id}.jsonl"))
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Repo {
    pub name: String,
    /// Main checkout (where `.git` lives). None for non-git directories.
    pub root: Option<PathBuf>,
}

/// Main checkout root for any path inside a repo or one of its worktrees.
pub fn repo_root(dir: &Path) -> Option<PathBuf> {
    let o = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    let common = PathBuf::from(String::from_utf8_lossy(&o.stdout).trim());
    // <repo>/.git -> <repo>; bare repos keep their own path
    if common.file_name().is_some_and(|n| n == ".git") { common.parent().map(Path::to_path_buf) } else { Some(common) }
}

/// `<repo>` for a path under `<repo>/.claude/worktrees/<name>`.
fn worktree_parent(dir: &Path) -> Option<&Path> {
    dir.ancestors().find(|a| a.ends_with(".claude/worktrees")).and_then(|w| w.parent()?.parent())
}

/// Maps a cwd to the repo it belongs to. Worktrees resolve to their main repo
/// via `git rev-parse --git-common-dir`. Results are cached.
#[derive(Default)]
pub struct RepoResolver {
    cache: HashMap<String, Repo>,
}

impl RepoResolver {
    pub fn repo_for(&mut self, cwd: &str) -> Repo {
        if let Some(r) = self.cache.get(cwd) {
            return r.clone();
        }
        let dir = Path::new(cwd);
        // A removed worktree can't be asked anymore, but `.claude/worktrees/<name>`
        // (the `claude --worktree` / agentdeck layout) still names its repo.
        let root = repo_root(dir).or_else(|| worktree_parent(dir).and_then(repo_root));
        let repo = match root {
            Some(root) => Repo {
                name: root.file_name().map(|n| n.to_string_lossy().trim_end_matches(".git").to_string()).unwrap_or_default(),
                root: Some(root),
            },
            // Not a git repo (or a deleted worktree elsewhere): fall back to the directory name.
            None => Repo {
                name: Path::new(cwd).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| cwd.into()),
                root: None,
            },
        };
        self.cache.insert(cwd.to_string(), repo.clone());
        repo
    }
}

pub fn ago(t: SystemTime) -> String {
    let s = SystemTime::now().duration_since(t).unwrap_or_default().as_secs();
    match s {
        0..60 => format!("{s}s"),
        60..3600 => format!("{}m", s / 60),
        3600..86400 => format!("{}h", s / 3600),
        _ => format!("{}d", s / 86400),
    }
}

/// All pane ids on the tmux server (empty when tmux isn't running).
pub fn tmux_panes() -> std::collections::HashSet<String> {
    Command::new("tmux")
        .args(["list-panes", "-a", "-F", "#{pane_id}"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).lines().map(str::to_owned).collect())
        .unwrap_or_default()
}

pub fn pane_exists(pane: &str) -> bool {
    Command::new("tmux").args(["display", "-p", "-t", pane, ""]).status().is_ok_and(|st| st.success())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pid_alive_sees_own_and_foreign_processes() {
        assert!(pid_alive(std::process::id()));
        assert!(pid_alive(1)); // launchd/init: EPERM, still alive
        assert!(!pid_alive(0));
        assert!(!pid_alive(u32::MAX));
        let mut child = Command::new("true").spawn().unwrap();
        let pid = child.id();
        child.wait().unwrap();
        assert!(!pid_alive(pid));
    }

    #[test]
    fn removed_worktree_resolves_to_its_repo() {
        let root = std::env::temp_dir().join(format!("agentdeck-sources-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let ok = Command::new("git").arg("-C").arg(&root).args(["init", "-q"]).status().unwrap().success();
        assert!(ok);
        let gone = root.join(".claude/worktrees/gone/sub");
        let repo = RepoResolver::default().repo_for(gone.to_str().unwrap());
        assert_eq!(repo.root.as_deref(), Some(root.as_path()));
        assert_eq!(repo.name, root.file_name().unwrap().to_string_lossy());

        let stray = root.parent().unwrap().join("agentdeck-no-such-dir");
        let repo = RepoResolver::default().repo_for(stray.to_str().unwrap());
        assert_eq!((repo.name.as_str(), repo.root), ("agentdeck-no-such-dir", None));
        let _ = std::fs::remove_dir_all(&root);
    }
}
