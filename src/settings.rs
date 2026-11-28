//! UI state that survives restarts: `$XDG_STATE_HOME/agentdeck/ui.json`
//! (default `~/.local/state/agentdeck/ui.json`).

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Grouping {
    Repo,
    Status,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub grouping: Grouping,
    pub show_ended: bool,
    /// Collapsed group keys, per grouping.
    pub collapsed: BTreeMap<String, BTreeSet<String>>,
    /// Where to look for repos to launch into (direct children that are git repos).
    pub repo_dirs: Vec<String>,
    /// Offered by the launch form after "default" (no `--model`): aliases or full model names.
    pub models: Vec<String>,
    /// Last model picked in the launch form; empty = default.
    pub launch_model: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            grouping: Grouping::Repo,
            show_ended: true,
            collapsed: BTreeMap::new(),
            repo_dirs: vec!["~/projects".into()],
            models: ["fable", "opus", "sonnet", "haiku"].map(String::from).into(),
            launch_model: String::new(),
        }
    }
}

fn path() -> PathBuf {
    let base = std::env::var_os("XDG_STATE_HOME").map(PathBuf::from).unwrap_or_else(|| {
        PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/state")
    });
    base.join("agentdeck").join("ui.json")
}

impl Settings {
    pub fn load() -> Self {
        std::fs::read_to_string(path()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
    }

    /// Best effort: a read-only home shouldn't break the UI.
    pub fn save(&self) {
        let p = path();
        let Ok(json) = serde_json::to_string_pretty(self) else { return };
        let _ = std::fs::create_dir_all(p.parent().unwrap());
        // write + rename so a crash never leaves a truncated file
        let tmp = p.with_extension("json.tmp");
        if std::fs::write(&tmp, json).is_ok() {
            let _ = std::fs::rename(tmp, p);
        }
    }

    fn key(&self) -> &'static str {
        match self.grouping {
            Grouping::Repo => "repo",
            Grouping::Status => "status",
        }
    }

    pub fn is_collapsed(&self, group: &str) -> bool {
        self.collapsed.get(self.key()).is_some_and(|s| s.contains(group))
    }

    pub fn set_collapsed(&mut self, group: &str, collapsed: bool) {
        let set = self.collapsed.entry(self.key().to_string()).or_default();
        if collapsed {
            set.insert(group.to_string());
        } else {
            set.remove(group);
        }
    }
}

pub fn expand_home(p: &str) -> PathBuf {
    match p.strip_prefix("~/") {
        Some(rest) => PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(rest),
        None => PathBuf::from(p),
    }
}
