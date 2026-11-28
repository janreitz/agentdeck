//! Ending sessions and tearing down their worktrees.

use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

/// A linked worktree (not the main checkout) a session works in.
#[derive(Debug, Clone)]
pub struct Worktree {
    pub path: PathBuf,
    pub repo_root: PathBuf,
    pub branch: Option<String>,
}

fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let o = Command::new("git").arg("-C").arg(dir).args(args).output().context("running git")?;
    if !o.status.success() {
        bail!("git {}: {}", args.join(" "), String::from_utf8_lossy(&o.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&o.stdout).trim().to_string())
}

/// The linked worktree containing `dir`, or None for a main checkout / non-repo.
pub fn linked_worktree(dir: &Path) -> Option<Worktree> {
    let top = PathBuf::from(git(dir, &["rev-parse", "--show-toplevel"]).ok()?);
    let root = crate::sources::repo_root(dir)?;
    if top == root {
        return None;
    }
    let branch = git(&top, &["symbolic-ref", "--short", "HEAD"]).ok();
    Some(Worktree { path: top, repo_root: root, branch })
}

fn alive(pid: u32) -> bool {
    Path::new(&format!("/proc/{pid}")).exists()
}

/// SIGTERM the claude process, escalating to SIGKILL after a few seconds.
/// Refuses pids that no longer belong to claude (pid reuse).
pub fn stop_process(pid: u32) -> Result<()> {
    if !alive(pid) {
        return Ok(());
    }
    let cmdline = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
    let argv0 = cmdline.split(|b| *b == 0).next().unwrap_or_default();
    let comm = std::fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default();
    if comm.trim() != "claude" && !String::from_utf8_lossy(argv0).contains("claude") {
        bail!("pid {pid} isn't claude anymore");
    }
    let signal = |sig: &str| Command::new("kill").args([sig, &pid.to_string()]).status();
    signal("-TERM").context("running kill")?;
    let start = Instant::now();
    while alive(pid) {
        if start.elapsed() > Duration::from_secs(3) {
            signal("-KILL").context("running kill")?;
            std::thread::sleep(Duration::from_millis(200));
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}

pub fn kill_pane(pane: &str) {
    let _ = Command::new("tmux").args(["kill-pane", "-t", pane]).status();
}

/// Removes the worktree, then deletes its branch if git considers it merged
/// (`branch -d`). Returns a note on what happened to the branch.
pub fn remove_worktree(wt: &Worktree, force: bool) -> Result<String> {
    let path = wt.path.to_string_lossy();
    if wt.path.exists() {
        let mut args = vec!["worktree", "remove"];
        if force {
            args.push("--force");
        }
        args.push(&path);
        git(&wt.repo_root, &args)?;
    } else {
        let _ = git(&wt.repo_root, &["worktree", "prune"]);
    }
    Ok(match &wt.branch {
        None => String::new(),
        Some(b) => match git(&wt.repo_root, &["branch", "-d", b]) {
            Ok(_) => format!("branch {b} deleted"),
            Err(_) => format!("branch {b} kept (not merged)"),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sh(dir: &Path, cmd: &str) {
        assert!(Command::new("sh").arg("-c").arg(cmd).current_dir(dir).status().unwrap().success(), "{cmd}");
    }

    #[test]
    fn removes_worktree_and_merged_branch_only() {
        let root = std::env::temp_dir().join(format!("agentdeck-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let root = root.canonicalize().unwrap();
        sh(&root, "git init -q -b main && git -c user.name=t -c user.email=t@t commit -q --allow-empty -m init");
        sh(&root, "git worktree add -q -b merged wt/merged && git worktree add -q -b work wt/work");
        sh(&root.join("wt/work"), "git -c user.name=t -c user.email=t@t commit -q --allow-empty -m wip");

        assert!(linked_worktree(&root).is_none(), "main checkout isn't a linked worktree");
        let merged = linked_worktree(&root.join("wt/merged")).unwrap();
        assert_eq!(merged.repo_root, root);
        assert_eq!(merged.branch.as_deref(), Some("merged"));
        assert_eq!(remove_worktree(&merged, false).unwrap(), "branch merged deleted");
        assert!(!root.join("wt/merged").exists());

        let work = linked_worktree(&root.join("wt/work")).unwrap();
        std::fs::write(root.join("wt/work/dirty.txt"), "x").unwrap();
        assert!(remove_worktree(&work, false).is_err(), "dirty worktree needs force");
        assert_eq!(remove_worktree(&work, true).unwrap(), "branch work kept (not merged)");
        assert!(!root.join("wt/work").exists());
        let _ = std::fs::remove_dir_all(&root);
    }
}
