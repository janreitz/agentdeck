//! Launching a session: worktree at `<repo>/.claude/worktrees/<name>` (the
//! layout `claude --worktree` uses), then `claude` in a new tmux window.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::Command;

/// A repo you can launch into.
#[derive(Debug, Clone)]
pub struct RepoChoice {
    pub name: String,
    pub root: PathBuf,
    /// Unix ms of the most recent session in this repo, for ordering.
    pub last_used: Option<u128>,
}

/// Main checkouts directly under each of `dirs` (worktrees have a `.git` *file*, skip them).
pub fn scan_repos(dirs: &[PathBuf]) -> Vec<PathBuf> {
    let mut out = vec![];
    for d in dirs {
        let Ok(rd) = std::fs::read_dir(d) else { continue };
        for e in rd.flatten() {
            if e.path().join(".git").is_dir() {
                out.push(e.path());
            }
        }
    }
    out
}

/// Subsequence match, case-insensitive: "dcad" matches "DraftCAD".
pub fn fuzzy(needle: &str, hay: &str) -> bool {
    let mut h = hay.chars().flat_map(char::to_lowercase);
    needle.chars().flat_map(char::to_lowercase).all(|n| h.any(|c| c == n))
}

fn git(root: &Path, args: &[&str]) -> Result<String> {
    let o = Command::new("git").arg("-C").arg(root).args(args).output().context("running git")?;
    if !o.status.success() {
        bail!("git {}: {}", args.join(" "), String::from_utf8_lossy(&o.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&o.stdout).trim().to_string())
}

/// What the main checkout is on, as the default base for new worktrees.
pub fn current_branch(root: &Path) -> String {
    git(root, &["symbolic-ref", "--short", "HEAD"]).unwrap_or_else(|_| "HEAD".into())
}

pub struct LaunchRequest {
    pub repo: RepoChoice,
    /// Branch name; also the worktree/window name (with `/` → `-`).
    pub name: String,
    pub base: String,
    pub prompt: String,
    /// `--model`; empty = claude's default.
    pub model: String,
}

/// One launched workspace, remembered for details and (later) cleanup.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Workspace {
    pub session_id: String,
    pub name: String,
    pub repo_root: PathBuf,
    pub worktree: PathBuf,
    pub branch: String,
    pub base: String,
    pub created_at: String,
    pub tmux_pane: Option<String>,
}

fn new_uuid() -> Result<String> {
    Ok(std::fs::read_to_string("/proc/sys/kernel/random/uuid").context("reading a uuid")?.trim().to_string())
}

/// Ensure `.claude/worktrees/` won't show up as untracked in the main checkout.
/// Uses the repo-local exclude file so nothing gets committed.
fn ensure_ignored(root: &Path, worktree_rel: &str) -> Result<()> {
    let ignored = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["check-ignore", "-q", worktree_rel])
        .status()
        .is_ok_and(|s| s.success());
    if !ignored {
        let common = PathBuf::from(git(root, &["rev-parse", "--path-format=absolute", "--git-common-dir"])?);
        let exclude = common.join("info").join("exclude");
        std::fs::create_dir_all(exclude.parent().unwrap())?;
        let mut text = std::fs::read_to_string(&exclude).unwrap_or_default();
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str("# added by agentdeck\n.claude/worktrees/\n");
        std::fs::write(&exclude, text)?;
    }
    Ok(())
}

pub fn validate_name(root: &Path, name: &str) -> Result<()> {
    if name.trim().is_empty() {
        bail!("name is required");
    }
    if git(root, &["check-ref-format", "--branch", name]).is_err() {
        bail!("'{name}' isn't a valid branch name");
    }
    if git(root, &["show-ref", "--verify", "--quiet", &format!("refs/heads/{name}")]).is_ok() {
        bail!("branch '{name}' already exists");
    }
    Ok(())
}

pub fn launch(req: &LaunchRequest) -> Result<Workspace> {
    if std::env::var_os("TMUX").is_none() {
        bail!("not running inside tmux");
    }
    let root = &req.repo.root;
    let name = req.name.trim();
    validate_name(root, name)?;
    let dir = name.replace('/', "-");
    let rel = format!(".claude/worktrees/{dir}");
    let worktree = root.join(&rel);
    if worktree.exists() {
        bail!("{} already exists", worktree.display());
    }
    let base = if req.base.trim().is_empty() { "HEAD" } else { req.base.trim() };
    git(root, &["rev-parse", "--verify", "--quiet", &format!("{base}^{{commit}}")])
        .map_err(|_| anyhow::anyhow!("base '{base}' not found"))?;

    ensure_ignored(root, &rel)?;
    git(root, &["worktree", "add", "-b", name, &rel, base])?;

    let session_id = new_uuid()?;
    let mut claude: Vec<&str> = vec!["claude", "--session-id", &session_id, "-n", &dir];
    if !req.model.trim().is_empty() {
        claude.extend(["--model", req.model.trim()]);
    }
    if !req.prompt.trim().is_empty() {
        claude.push(req.prompt.trim());
    }
    // `sh -c '"$@"; exec $SHELL' agentdeck claude …`: args travel as argv, so
    // the prompt needs no quoting, and you land in a shell when claude exits.
    let out = Command::new("tmux")
        .args(["new-window", "-d", "-P", "-F", "#{pane_id}", "-n", &dir, "-c"])
        .arg(&worktree)
        .args(["--", "sh", "-c", "\"$@\"; exec \"${SHELL:-sh}\"", "agentdeck"])
        .args(&claude)
        .output()
        .context("running tmux")?;
    if !out.status.success() {
        bail!("tmux new-window: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    let pane = String::from_utf8_lossy(&out.stdout).trim().to_string();

    let ws = Workspace {
        session_id,
        name: dir,
        repo_root: root.clone(),
        worktree,
        branch: name.to_string(),
        base: base.to_string(),
        created_at: jiff::Timestamp::now().to_string(),
        tmux_pane: (!pane.is_empty()).then_some(pane),
    };
    let mut all = load_workspaces();
    all.push(ws.clone());
    save_workspaces(&all);
    Ok(ws)
}

/// True when the pane's foreground process is a plain shell (claude has exited).
pub fn pane_at_shell(pane: &str) -> bool {
    Command::new("tmux")
        .args(["display", "-p", "-t", pane, "#{pane_current_command}"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .is_some_and(|o| matches!(String::from_utf8_lossy(&o.stdout).trim(), "sh" | "bash" | "zsh" | "fish" | "dash"))
}

/// Types `claude --resume <id>` into a pane that's sitting at a shell.
pub fn resume_in_pane(pane: &str, session_id: &str) -> Result<()> {
    let cmd = format!("claude --resume {session_id}");
    let ok = Command::new("tmux")
        .args(["send-keys", "-t", pane, "-l", &cmd, ";", "send-keys", "-t", pane, "Enter"])
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        bail!("tmux send-keys to {pane} failed");
    }
    Ok(())
}

/// New background tmux window in `cwd` running `claude --resume <id>`, dropping
/// into a shell when claude exits (like `launch`). Returns the pane id.
pub fn resume_in_window(cwd: &Path, session_id: &str, name: &str) -> Result<String> {
    if std::env::var_os("TMUX").is_none() {
        bail!("not running inside tmux");
    }
    let out = Command::new("tmux")
        .args(["new-window", "-d", "-P", "-F", "#{pane_id}", "-n", name, "-c"])
        .arg(cwd)
        .args(["--", "sh", "-c", "\"$@\"; exec \"${SHELL:-sh}\"", "agentdeck", "claude", "--resume", session_id])
        .output()
        .context("running tmux")?;
    if !out.status.success() {
        bail!("tmux new-window: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Remembers the window a workspace's session now runs in (after a resume).
pub fn set_workspace_pane(session_id: &str, pane: &str) {
    let mut all = load_workspaces();
    for w in all.iter_mut().filter(|w| w.session_id == session_id) {
        w.tmux_pane = Some(pane.to_string());
    }
    save_workspaces(&all);
}

fn registry_path() -> PathBuf {
    let base = std::env::var_os("XDG_STATE_HOME").map(PathBuf::from).unwrap_or_else(|| {
        PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/state")
    });
    base.join("agentdeck").join("workspaces.json")
}

pub fn load_workspaces() -> Vec<Workspace> {
    std::fs::read_to_string(registry_path()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

/// Drops a cleaned-up workspace from the registry.
pub fn forget_workspace(session_id: &str) {
    let mut all = load_workspaces();
    all.retain(|w| w.session_id != session_id);
    save_workspaces(&all);
}

fn save_workspaces(all: &[Workspace]) {
    let p = registry_path();
    let _ = std::fs::create_dir_all(p.parent().unwrap());
    if let Ok(json) = serde_json::to_string_pretty(all) {
        let tmp = p.with_extension("json.tmp");
        if std::fs::write(&tmp, json).is_ok() {
            let _ = std::fs::rename(tmp, p);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fuzzy;

    #[test]
    fn fuzzy_matches_subsequences() {
        assert!(fuzzy("dcad", "DraftCAD"));
        assert!(fuzzy("", "anything"));
        assert!(!fuzzy("xyz", "DraftCAD"));
    }
}
