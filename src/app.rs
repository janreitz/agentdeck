use crate::ci::{CiKey, CiStatus, CiWatcher};
use crate::cleanup::{self, Worktree};
use crate::git::{GitState, GitWatcher};
use crate::launcher::{self, LaunchRequest, RepoChoice, Workspace};
use crate::limits::{self, Attribution, Limits};
pub use crate::settings::Grouping;
use crate::settings::Settings;
use crate::sources::{self, LiveSession, RepoResolver};
use crate::summary::{Activity, TranscriptTail};
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Ordered by how much it wants your attention (lowest first).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Status {
    /// Launched by us, window open, but claude hasn't registered yet: usually
    /// sitting on the folder-trust prompt or an error. Look at the window.
    NotStarted,
    /// Live, not busy, but a tool call is outstanding: most likely a permission prompt.
    NeedsApproval,
    /// Live, turn finished: waiting for your next prompt.
    Idle,
    Busy,
    /// Process gone.
    Ended,
}

impl Status {
    pub fn label(self) -> &'static str {
        match self {
            Status::NotStarted => "not started",
            Status::NeedsApproval => "needs approval",
            Status::Idle => "your turn",
            Status::Busy => "working",
            Status::Ended => "ended",
        }
    }
}

const TRACK_WINDOW: Duration = Duration::from_secs(7 * 24 * 3600);
/// `~/.claude.json` is ~250KB; no need to re-read it every tick.
const LIMITS_REFRESH: Duration = Duration::from_secs(10);

pub struct Session {
    pub id: String,
    pub repo: String,
    pub repo_root: Option<PathBuf>,
    pub live: Option<LiveSession>,
    pub tail: Option<TranscriptTail>,
    /// `<session>/subagents/agent-*.jsonl`: their tokens count toward the limits too.
    pub subagents: HashMap<PathBuf, TranscriptTail>,
    pub mtime: Option<SystemTime>,
    /// Placeholder for a launched workspace that hasn't shown up as a session yet.
    pub not_started: Option<String>,
}

impl Session {
    pub fn status(&self) -> Status {
        if self.not_started.is_some() {
            return Status::NotStarted;
        }
        let Some(live) = &self.live else { return Status::Ended };
        let pending = self.tail.as_ref().is_some_and(|t| matches!(t.summary.activity(), Activity::InTool(_)));
        match live.status.as_deref() {
            Some("busy") => Status::Busy,
            _ if pending => Status::NeedsApproval,
            _ => Status::Idle,
        }
    }

    pub fn display_name(&self) -> String {
        let s = self.tail.as_ref().map(|t| &t.summary);
        s.and_then(|s| s.title.clone())
            .or_else(|| self.live.as_ref().and_then(|l| l.name.clone()))
            .or_else(|| s.and_then(|s| s.last_prompt.clone()))
            .or_else(|| self.not_started.clone())
            .unwrap_or_else(|| self.id[..8.min(self.id.len())].to_string())
    }

    /// API-equivalent $ in `[from, to)`, including subagents.
    pub fn spend_between(&self, from: i64, to: i64) -> f64 {
        self.tail.iter().chain(self.subagents.values()).map(|t| t.summary.spend_between(from, to)).sum()
    }

    pub fn total_spend(&self) -> f64 {
        self.spend_between(i64::MIN, i64::MAX)
    }

    pub fn shown(&self, ended_window: Duration) -> bool {
        let has_content = self.tail.as_ref().is_some_and(|t| t.summary.last_activity.is_some());
        self.live.is_some()
            || self.not_started.is_some()
            || (has_content && self.mtime.is_some_and(|m| m.elapsed().unwrap_or_default() < ended_window))
    }

    fn poll_subagents(&mut self) {
        let Some(main) = self.tail.as_ref().map(|t| t.path.clone()) else { return };
        let dir = main.with_extension("").join("subagents");
        if let Ok(rd) = std::fs::read_dir(&dir) {
            for e in rd.flatten() {
                let p = e.path();
                if p.extension().is_some_and(|x| x == "jsonl") {
                    self.subagents.entry(p.clone()).or_insert_with(|| TranscriptTail::new(&p));
                }
            }
        }
        for t in self.subagents.values_mut() {
            let _ = t.poll();
        }
    }

    pub fn cwd(&self) -> Option<&str> {
        self.live.as_ref().map(|l| l.cwd.as_str()).or_else(|| self.tail.as_ref()?.summary.cwd.as_deref())
    }

    /// `/` search: fuzzy over the title, repo and branch.
    pub fn matches(&self, query: &str) -> bool {
        let branch = self.tail.as_ref().and_then(|t| t.summary.git_branch.as_deref()).unwrap_or_default();
        [self.display_name().as_str(), &self.repo, branch].iter().any(|h| launcher::fuzzy(query, h))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Row {
    Group(String),
    Session(String),
}

pub struct Group {
    pub key: String,
    pub sessions: Vec<String>,
    pub best: Status,
}

pub enum Mode {
    Normal,
    PickRepo { filter: String, selected: usize },
    Launch(LaunchForm),
    Confirm(Confirm),
    /// `/`: the tree shows only matching sessions, collapsed groups opened up.
    Search { query: String },
}

/// A pending `x` (end) / `X` (end + remove worktree), waiting for y/n.
pub struct Confirm {
    pub session_id: String,
    pub title: String,
    /// What will happen, then warnings (`true`).
    pub lines: Vec<(String, bool)>,
    pid: Option<u32>,
    /// agentdeck-launched window to close.
    pane: Option<String>,
    /// Set for cleanup.
    worktree: Option<Worktree>,
    /// Dirty worktree: `git worktree remove --force`.
    force: bool,
}

pub const FIELDS: [&str; 4] = ["name", "base", "model", "prompt"];
/// The field that's a selector (←/→) rather than text.
pub const MODEL_FIELD: usize = 2;

pub struct LaunchForm {
    pub repo: RepoChoice,
    /// name (= branch), base, model (one of `models`, "" = default), initial prompt
    pub fields: [String; 4],
    /// "" (claude's default) first, then the configured models.
    pub models: Vec<String>,
    pub focus: usize,
    pub error: Option<String>,
}

impl LaunchForm {
    /// ←/→ on the model selector, wrapping around.
    pub fn cycle_model(&mut self, by: isize) {
        let n = self.models.len() as isize;
        let cur = self.models.iter().position(|m| *m == self.fields[MODEL_FIELD]).unwrap_or(0) as isize;
        self.fields[MODEL_FIELD] = self.models[(cur + by).rem_euclid(n) as usize].clone();
    }
}

pub struct App {
    pub mode: Mode,
    pub git: GitWatcher,
    pub ci: CiWatcher,
    /// Repos offered by the picker, computed when it opens.
    pub repo_choices: Vec<RepoChoice>,
    pub workspaces: Vec<Workspace>,
    /// Select this session as soon as it shows up (after a launch).
    pending_select: Option<String>,
    pub home: PathBuf,
    pub sessions: HashMap<String, Session>,
    pub settings: Settings,
    /// Ended sessions stay in the tree this long.
    pub ended_window: Duration,
    pub limits: Option<Limits>,
    pub five_hour: Option<Attribution>,
    pub weekly: Option<Attribution>,
    limits_read: Option<Instant>,
    pub groups: Vec<Group>,
    pub rows: Vec<Row>,
    pub selected: usize,
    pub popup: bool,
    pub message: Option<String>,
    /// `u`: spell out PR / run links so the terminal can make them clickable.
    pub show_links: bool,
    repos: RepoResolver,
}

impl App {
    pub fn new(popup: bool) -> Self {
        Self {
            mode: Mode::Normal,
            git: GitWatcher::spawn(),
            ci: CiWatcher::spawn(),
            repo_choices: vec![],
            workspaces: launcher::load_workspaces(),
            pending_select: None,
            home: sources::claude_home(),
            sessions: HashMap::new(),
            settings: Settings::load(),
            ended_window: Duration::from_secs(48 * 3600),
            limits: None,
            five_hour: None,
            weekly: None,
            limits_read: None,
            groups: vec![],
            rows: vec![],
            selected: 0,
            popup,
            message: None,
            show_links: false,
            repos: RepoResolver::default(),
        }
    }

    pub fn refresh(&mut self) {
        let live: HashMap<String, LiveSession> =
            sources::live_sessions(&self.home).into_iter().map(|l| (l.session_id.clone(), l)).collect();
        // Track a full week so weekly-limit attribution sees every session in the window.
        let recent = sources::recent_transcripts(&self.home, TRACK_WINDOW);

        let mut wanted: HashMap<String, (Option<PathBuf>, Option<SystemTime>)> = HashMap::new();
        for t in recent {
            wanted.insert(t.session_id, (Some(t.path), Some(t.mtime)));
        }
        for (id, l) in &live {
            let e = wanted.entry(id.clone()).or_insert((None, None));
            if e.0.is_none() {
                let p = sources::transcript_path(&self.home, &l.cwd, id);
                e.1 = p.metadata().and_then(|m| m.modified()).ok();
                e.0 = Some(p);
            }
        }
        self.sessions.retain(|id, _| wanted.contains_key(id));

        for (id, (path, mtime)) in wanted {
            let s = self.sessions.entry(id.clone()).or_insert_with(|| Session {
                id: id.clone(),
                repo: String::new(),
                repo_root: None,
                live: None,
                tail: None,
                subagents: HashMap::new(),
                mtime: None,
                not_started: None,
            });
            s.live = live.get(&id).cloned();
            s.mtime = mtime;
            if let Some(p) = path.filter(|p| p.exists()) {
                let tail = s.tail.get_or_insert_with(|| TranscriptTail::new(&p));
                let _ = tail.poll();
                s.poll_subagents();
            }
            if s.repo.is_empty() {
                if let Some(cwd) = s.cwd().map(str::to_owned) {
                    let r = self.repos.repo_for(&cwd);
                    s.repo = r.name;
                    s.repo_root = r.root;
                }
            }
        }
        self.add_not_started();
        self.refresh_limits();
        let dirs = self
            .sessions
            .values()
            .filter(|s| s.shown(self.ended_window))
            .filter_map(|s| s.cwd().map(PathBuf::from))
            .collect();
        self.git.watch(dirs);
        let ci = self
            .sessions
            .values()
            .filter(|s| s.shown(self.ended_window))
            .filter_map(|s| {
                let dir = PathBuf::from(s.cwd()?);
                let branch = self.git.get(&dir)?.remote_branch()?.to_string();
                Some(CiKey { repo: s.repo_root.clone().unwrap_or_else(|| dir.clone()), branch, dir })
            })
            .collect();
        self.ci.watch(ci);
        self.rebuild();
    }

    fn refresh_limits(&mut self) {
        if self.limits_read.is_none_or(|t| t.elapsed() >= LIMITS_REFRESH) {
            self.limits = limits::read();
            self.limits_read = Some(Instant::now());
        }
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as i64;
        let spend = |from, to| self.sessions.values().map(|s| s.spend_between(from, to)).sum::<f64>();
        let attr = |w: Option<limits::Window>, l: &Limits| w.and_then(|w| Attribution::new(w, l.fetched_at, now, &spend));
        (self.five_hour, self.weekly) = match &self.limits {
            Some(l) => (attr(l.five_hour, l), attr(l.weekly, l)),
            None => (None, None),
        };
    }

    /// (5h points, weekly points) a session contributed to the current windows.
    pub fn contribution(&self, s: &Session) -> (Option<f64>, Option<f64>) {
        let pts = |a: &Option<Attribution>| {
            a.as_ref().and_then(|a| a.points(s.spend_between(a.window.start, a.window.resets_at)))
        };
        (pts(&self.five_hour), pts(&self.weekly))
    }

    pub fn is_collapsed(&self, group: &str) -> bool {
        self.settings.is_collapsed(group)
    }

    fn search_query(&self) -> Option<&str> {
        match &self.mode {
            Mode::Search { query } => Some(query),
            _ => None,
        }
    }

    pub fn rebuild(&mut self) {
        let selected_row = self.rows.get(self.selected).cloned();
        let query = self.search_query().map(str::to_owned);

        let mut by_key: HashMap<String, Vec<&Session>> = HashMap::new();
        for s in self.sessions.values() {
            if !s.shown(self.ended_window) || (!self.settings.show_ended && s.live.is_none()) {
                continue;
            }
            if query.as_deref().is_some_and(|q| !s.matches(q)) {
                continue;
            }
            let key = match self.settings.grouping {
                Grouping::Repo => if s.repo.is_empty() { "?".into() } else { s.repo.clone() },
                Grouping::Status => s.status().label().to_string(),
            };
            by_key.entry(key).or_default().push(s);
        }
        let mut groups: Vec<(Group, Option<SystemTime>)> = by_key
            .into_iter()
            .map(|(key, mut ss)| {
                ss.sort_by(|a, b| a.status().cmp(&b.status()).then(b.mtime.cmp(&a.mtime)));
                let best = ss.iter().map(|s| s.status()).min().unwrap_or(Status::Ended);
                let newest = ss.iter().filter_map(|s| s.mtime).max();
                (Group { key, sessions: ss.iter().map(|s| s.id.clone()).collect(), best }, newest)
            })
            .collect();
        // Groups wanting attention first, then most recently active.
        groups.sort_by(|(a, an), (b, bn)| a.best.cmp(&b.best).then(bn.cmp(an)).then(a.key.cmp(&b.key)));
        let groups: Vec<Group> = groups.into_iter().map(|(g, _)| g).collect();

        self.rows.clear();
        for g in &groups {
            self.rows.push(Row::Group(g.key.clone()));
            if query.is_some() || !self.settings.is_collapsed(&g.key) {
                self.rows.extend(g.sessions.iter().cloned().map(Row::Session));
            }
        }
        self.groups = groups;
        let pending = self.pending_select.as_ref().and_then(|id| self.rows.iter().position(|r| *r == Row::Session(id.clone())));
        if pending.is_some() {
            self.pending_select = None;
        }
        // A session that's now folded away (e.g. after a search): land on its group.
        let fallback = |r: &Row| match r {
            Row::Session(id) => groups_row(&self.groups, id).and_then(|k| self.rows.iter().position(|x| matches!(x, Row::Group(g) if *g == k))),
            Row::Group(_) => None,
        };
        self.selected = pending
            .or_else(|| selected_row.as_ref().and_then(|r| self.rows.iter().position(|x| x == r).or_else(|| fallback(r))))
            .unwrap_or(self.selected)
            .min(self.rows.len().saturating_sub(1));
    }

    /// `/`: start filtering the tree.
    pub fn start_search(&mut self) {
        self.mode = Mode::Search { query: String::new() };
        self.rebuild();
    }

    /// Re-filter after the query changed and put the cursor on the first match.
    pub fn edit_search(&mut self, f: impl FnOnce(&mut String)) {
        let Mode::Search { query } = &mut self.mode else { return };
        f(query);
        self.rebuild();
        self.selected = self.rows.iter().position(|r| matches!(r, Row::Session(_))).unwrap_or(0);
    }

    /// Leave search, keeping the cursor on the session it was on.
    pub fn end_search(&mut self) {
        self.mode = Mode::Normal;
        self.rebuild();
    }

    /// Move between matches, skipping the group headers.
    pub fn move_match(&mut self, d: isize) {
        let sessions: Vec<usize> =
            self.rows.iter().enumerate().filter(|(_, r)| matches!(r, Row::Session(_))).map(|(i, _)| i).collect();
        let Some(cur) = sessions.iter().position(|&i| i >= self.selected) else {
            if let Some(&last) = sessions.last() {
                self.selected = last;
            }
            return;
        };
        // On a group header, `cur` is the session below it: moving down lands there.
        let d = if sessions[cur] != self.selected && d > 0 { d - 1 } else { d };
        let to = (cur as isize + d).clamp(0, sessions.len() as isize - 1) as usize;
        self.selected = sessions[to];
    }

    pub fn group(&self, key: &str) -> Option<&Group> {
        self.groups.iter().find(|g| g.key == key)
    }

    pub fn selected_session(&self) -> Option<&Session> {
        match self.rows.get(self.selected)? {
            Row::Session(id) => self.sessions.get(id),
            Row::Group(_) => None,
        }
    }

    pub fn move_by(&mut self, d: isize) {
        let n = self.rows.len() as isize;
        if n > 0 {
            self.selected = (self.selected as isize + d).clamp(0, n - 1) as usize;
        }
    }

    pub fn selected_group_key(&self) -> Option<String> {
        match self.rows.get(self.selected)? {
            Row::Group(k) => Some(k.clone()),
            Row::Session(id) => {
                let s = self.sessions.get(id)?;
                self.groups.iter().find(|g| g.sessions.contains(&s.id)).map(|g| g.key.clone())
            }
        }
    }

    pub fn collapse(&mut self) {
        if let Some(k) = self.selected_group_key() {
            self.settings.set_collapsed(&k, true);
            self.settings.save();
            self.rebuild();
            self.selected = self.rows.iter().position(|r| matches!(r, Row::Group(g) if *g == k)).unwrap_or(0);
        }
    }

    pub fn expand(&mut self) {
        if let Some(Row::Group(k)) = self.rows.get(self.selected).cloned() {
            self.settings.set_collapsed(&k, false);
            self.settings.save();
            self.rebuild();
        }
    }

    pub fn toggle_grouping(&mut self) {
        self.settings.grouping = match self.settings.grouping {
            Grouping::Repo => Grouping::Status,
            Grouping::Status => Grouping::Repo,
        };
        self.settings.save();
        self.rebuild();
    }

    pub fn toggle_ended(&mut self) {
        self.settings.show_ended = !self.settings.show_ended;
        self.settings.save();
        self.rebuild();
    }

    /// Switch the tmux client to the session's pane, resuming it first if it
    /// ended. Returns true on success.
    pub fn jump(&mut self) -> bool {
        let Some(s) = self.selected_session() else { return false };
        if s.status() == Status::Ended {
            return self.resume();
        }
        // A launched workspace's window outlives claude (it drops into a shell), so
        // fall back to its pane while that still exists.
        let ws_pane = self.workspace_pane(&s.id);
        let Some(pane) = s.live.as_ref().and_then(|l| l.tmux_pane()).map(str::to_owned).or(ws_pane) else {
            self.message = Some("session isn't running in tmux".into());
            return false;
        };
        self.switch_to(&pane)
    }

    fn switch_to(&mut self, pane: &str) -> bool {
        let ok = std::process::Command::new("tmux")
            .args(["switch-client", "-t", pane, ";", "select-window", "-t", pane, ";", "select-pane", "-t", pane])
            .status()
            .is_ok_and(|st| st.success());
        if !ok {
            self.message = Some(format!("tmux couldn't switch to {pane}"));
        }
        ok
    }

    /// `claude --resume <id>` in the session's directory: in its agentdeck window
    /// if that's sitting at a shell, else in a new window.
    fn resume(&mut self) -> bool {
        let Some(s) = self.selected_session() else { return false };
        let id = s.id.clone();
        let Some(cwd) = s.cwd().map(PathBuf::from) else {
            self.message = Some("don't know where this session ran".into());
            return false;
        };
        if !cwd.is_dir() {
            self.message = Some(format!("{} is gone (cleaned up?) — can't resume there", cwd.display()));
            return false;
        }
        let name = match self.workspace(&id) {
            Some(w) => w.name.clone(),
            None => format!("resume-{}", &id[..8.min(id.len())]),
        };
        let idle_pane = self.workspace_pane(&id).filter(|p| launcher::pane_at_shell(p));
        let res = match idle_pane {
            Some(p) => launcher::resume_in_pane(&p, &id).map(|_| p),
            None => launcher::resume_in_window(&cwd, &id, &name),
        };
        match res {
            Ok(pane) => {
                if self.workspace(&id).is_some_and(|w| w.tmux_pane.as_deref() != Some(&pane)) {
                    launcher::set_workspace_pane(&id, &pane);
                    self.workspaces = launcher::load_workspaces();
                }
                self.switch_to(&pane)
            }
            Err(e) => {
                self.message = Some(format!("resume failed: {e:#}"));
                false
            }
        }
    }
}

fn groups_row(groups: &[Group], session_id: &str) -> Option<String> {
    groups.iter().find(|g| g.sessions.iter().any(|s| s == session_id)).map(|g| g.key.clone())
}

impl App {
    /// Launched workspaces whose window is open but whose claude never registered.
    fn add_not_started(&mut self) {
        let pending: Vec<&Workspace> = self
            .workspaces
            .iter()
            .filter(|w| !self.sessions.contains_key(&w.session_id) && w.tmux_pane.is_some())
            .collect();
        if pending.is_empty() {
            return;
        }
        let panes = sources::tmux_panes();
        let mut add = vec![];
        for w in pending {
            if w.tmux_pane.as_ref().is_some_and(|p| panes.contains(p)) {
                add.push(Session {
                    id: w.session_id.clone(),
                    repo: w.repo_root.file_name().unwrap_or_default().to_string_lossy().into_owned(),
                    repo_root: Some(w.repo_root.clone()),
                    live: None,
                    tail: None,
                    subagents: HashMap::new(),
                    mtime: None,
                    not_started: Some(w.branch.clone()),
                });
            }
        }
        for s in add {
            self.sessions.insert(s.id.clone(), s);
        }
    }

    pub fn git_state(&self, s: &Session) -> Option<GitState> {
        self.git.get(std::path::Path::new(s.cwd()?))
    }

    /// CI of the branch the session's checkout is on (once it's pushed).
    pub fn ci_state(&self, s: &Session) -> Option<CiStatus> {
        let cwd = s.cwd()?;
        let branch = self.git_state(s)?.remote_branch()?.to_string();
        let repo = s.repo_root.clone().unwrap_or_else(|| PathBuf::from(cwd));
        self.ci.get(&repo, &branch)
    }

    /// The agentdeck-launched window's pane, while it still exists.
    fn workspace_pane(&self, session_id: &str) -> Option<String> {
        self.workspace(session_id).and_then(|w| w.tmux_pane.clone()).filter(|p| sources::pane_exists(p))
    }

    pub fn workspace(&self, session_id: &str) -> Option<&Workspace> {
        self.workspaces.iter().find(|w| w.session_id == session_id)
    }

    /// Repos seen in sessions plus main checkouts under `settings.repo_dirs`,
    /// most recently used first.
    fn collect_repos(&self) -> Vec<RepoChoice> {
        let mut by_root: HashMap<PathBuf, RepoChoice> = HashMap::new();
        for s in self.sessions.values() {
            let Some(root) = &s.repo_root else { continue };
            let used = s.mtime.and_then(|m| m.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_millis());
            let e = by_root.entry(root.clone()).or_insert_with(|| RepoChoice {
                name: s.repo.clone(),
                root: root.clone(),
                last_used: None,
            });
            e.last_used = e.last_used.max(used);
        }
        let dirs: Vec<PathBuf> = self.settings.repo_dirs.iter().map(|d| crate::settings::expand_home(d)).collect();
        for root in launcher::scan_repos(&dirs) {
            let name = root.file_name().unwrap_or_default().to_string_lossy().into_owned();
            by_root.entry(root.clone()).or_insert(RepoChoice { name, root, last_used: None });
        }
        let mut v: Vec<RepoChoice> = by_root.into_values().collect();
        v.sort_by(|a, b| b.last_used.cmp(&a.last_used).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
        v
    }

    pub fn filtered_repos(&self, filter: &str) -> Vec<&RepoChoice> {
        self.repo_choices.iter().filter(|r| launcher::fuzzy(filter, &r.name)).collect()
    }

    /// `n`: open the repo picker, preselecting the repo under the cursor.
    pub fn start_launch(&mut self) {
        self.repo_choices = self.collect_repos();
        let current = match self.rows.get(self.selected) {
            Some(Row::Session(id)) => self.sessions.get(id).and_then(|s| s.repo_root.clone()),
            Some(Row::Group(k)) => self.group(k).and_then(|g| g.sessions.first()).and_then(|id| self.sessions[id].repo_root.clone()),
            None => None,
        };
        let selected = current.and_then(|c| self.repo_choices.iter().position(|r| r.root == c)).unwrap_or(0);
        self.mode = Mode::PickRepo { filter: String::new(), selected };
    }

    pub fn pick_repo(&mut self) {
        let Mode::PickRepo { filter, selected } = &self.mode else { return };
        let Some(repo) = self.filtered_repos(filter).get(*selected).map(|r| (*r).clone()) else { return };
        let base = launcher::current_branch(&repo.root);
        let mut models = vec![String::new()];
        models.extend(self.settings.models.iter().filter(|m| !m.trim().is_empty()).cloned());
        let model = Some(self.settings.launch_model.clone()).filter(|m| models.contains(m)).unwrap_or_default();
        self.mode = Mode::Launch(LaunchForm {
            repo,
            fields: [String::new(), base, model, String::new()],
            models,
            focus: 0,
            error: None,
        });
    }

    pub fn submit_launch(&mut self) {
        let Mode::Launch(form) = &mut self.mode else { return };
        let req = LaunchRequest {
            repo: form.repo.clone(),
            name: form.fields[0].clone(),
            base: form.fields[1].clone(),
            model: form.fields[MODEL_FIELD].clone(),
            prompt: form.fields[3].clone(),
        };
        match launcher::launch(&req) {
            Ok(ws) => {
                self.message = Some(format!("launched {} in {} — ⏎ to jump once it shows up", ws.branch, ws.worktree.display()));
                self.pending_select = Some(ws.session_id.clone());
                self.workspaces.push(ws);
                self.settings.launch_model = req.model;
                self.settings.save();
                self.mode = Mode::Normal;
            }
            Err(e) => form.error = Some(format!("{e:#}")),
        }
    }
}

impl App {
    /// `x` / `X`: work out what ending (and, with `cleanup`, removing the
    /// worktree of) the selected session involves and ask for confirmation.
    pub fn start_end(&mut self, cleanup: bool) {
        let Some(s) = self.selected_session() else { return };
        let id = s.id.clone();
        let pid = s.live.as_ref().map(|l| l.pid);
        let pane = self.workspace_pane(&id);
        let name = s.display_name();
        let mut lines = vec![];
        if let Some(p) = pid {
            lines.push((format!("stop claude (pid {p})"), false));
        }
        if let Some(p) = &pane {
            lines.push((format!("close its tmux window ({p})"), false));
        }
        let mut worktree = None;
        let mut force = false;
        if cleanup {
            let wt = self.workspace(&id).map(|w| Worktree {
                path: w.worktree.clone(),
                repo_root: w.repo_root.clone(),
                branch: Some(w.branch.clone()),
            });
            let wt = wt.or_else(|| s.cwd().and_then(|c| cleanup::linked_worktree(std::path::Path::new(c))));
            let Some(wt) = wt else {
                self.message = Some("not in a worktree — nothing to clean up (x ends the session)".into());
                return;
            };
            let others: Vec<String> = self
                .sessions
                .values()
                .filter(|o| o.id != id && o.live.is_some())
                .filter(|o| o.cwd().is_some_and(|c| std::path::Path::new(c).starts_with(&wt.path)))
                .map(|o| o.display_name())
                .collect();
            if !others.is_empty() {
                self.message = Some(format!("another live session uses this worktree: {}", others.join(", ")));
                return;
            }
            lines.push((format!("remove worktree {}", wt.path.display()), false));
            if let Some(b) = &wt.branch {
                lines.push((format!("delete branch {b} if it's merged, otherwise keep it"), false));
            }
            if let Some(g) = crate::git::status(&wt.path) {
                if g.dirty() {
                    force = true;
                    lines.push((format!("{} changed + {} untracked files will be LOST", g.changed, g.untracked), true));
                }
                match &g.upstream {
                    None => lines.push(("branch was never pushed".into(), true)),
                    Some(u) if g.ahead > 0 => lines.push((format!("{} commits not pushed to {u}", g.ahead), true)),
                    _ => {}
                }
            }
            worktree = Some(wt);
        } else if pid.is_none() && pane.is_none() {
            self.message = Some("already ended (X removes its worktree)".into());
            return;
        }
        let title = if cleanup { format!(" clean up {name} ") } else { format!(" end {name} ") };
        self.mode = Mode::Confirm(Confirm { session_id: id, title, lines, pid, pane, worktree, force });
    }

    pub fn confirm_end(&mut self) {
        let Mode::Confirm(c) = std::mem::replace(&mut self.mode, Mode::Normal) else { return };
        let mut notes = vec![];
        if let Some(pid) = c.pid {
            if let Err(e) = cleanup::stop_process(pid) {
                self.message = Some(format!("{e:#}"));
                return;
            }
            notes.push("session ended".to_string());
        }
        if let Some(p) = &c.pane {
            cleanup::kill_pane(p);
            notes.push("window closed".into());
        }
        if let Some(wt) = &c.worktree {
            match cleanup::remove_worktree(wt, c.force) {
                Ok(branch) => {
                    notes.push("worktree removed".into());
                    if !branch.is_empty() {
                        notes.push(branch);
                    }
                    launcher::forget_workspace(&c.session_id);
                    self.workspaces.retain(|w| w.session_id != c.session_id);
                }
                Err(e) => notes.push(format!("worktree not removed: {e:#}")),
            }
        }
        self.message = Some(notes.join(" · "));
        self.refresh();
    }
}

#[cfg(test)]
mod launch_form_tests {
    use super::*;

    #[test]
    fn model_selector_wraps_both_ways() {
        let mut f = LaunchForm {
            repo: RepoChoice { name: "r".into(), root: PathBuf::from("/r"), last_used: None },
            fields: Default::default(),
            models: ["", "fable", "opus"].map(String::from).into(),
            focus: MODEL_FIELD,
            error: None,
        };
        f.cycle_model(1);
        assert_eq!(f.fields[MODEL_FIELD], "fable");
        f.cycle_model(-1);
        f.cycle_model(-1);
        assert_eq!(f.fields[MODEL_FIELD], "opus");
        f.cycle_model(1);
        assert_eq!(f.fields[MODEL_FIELD], "");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(id: &str, repo: &str, title: &str, live: bool) -> Session {
        let mut tail = TranscriptTail::new("/nonexistent");
        tail.summary.title = Some(title.into());
        tail.summary.last_activity = Some("2026-01-01T00:00:00Z".into());
        Session {
            id: id.into(),
            repo: repo.into(),
            repo_root: None,
            live: live.then(|| serde_json::from_value(serde_json::json!({"pid": 1, "sessionId": id, "cwd": "/"})).unwrap()),
            tail: Some(tail),
            subagents: HashMap::new(),
            mtime: Some(SystemTime::now()),
            not_started: None,
        }
    }

    fn shown_sessions(app: &App) -> Vec<&str> {
        app.rows.iter().filter_map(|r| if let Row::Session(id) = r { Some(id.as_str()) } else { None }).collect()
    }

    #[test]
    fn search_filters_respects_ended_toggle_and_opens_collapsed_groups() {
        let mut app = App::new(false);
        app.settings = Settings::default();
        app.sessions.clear();
        for s in [
            session("a", "agentdeck", "find in sessions", true),
            session("b", "agentdeck", "git column", true),
            session("c", "draftcad", "fix sessions export", false),
        ] {
            app.sessions.insert(s.id.clone(), s);
        }
        app.settings.set_collapsed("draftcad", true);
        app.rebuild();
        assert!(!shown_sessions(&app).contains(&"c"));

        app.start_search();
        app.edit_search(|q| q.push_str("sess"));
        let mut got = shown_sessions(&app);
        got.sort();
        assert_eq!(got, ["a", "c"], "matches inside a collapsed group show up");
        assert!(matches!(app.rows[app.selected], Row::Session(_)), "cursor on the first match");

        app.edit_search(|q| q.push_str("exp"));
        assert_eq!(shown_sessions(&app), ["c"]);
        app.end_search();
        assert_eq!(app.rows[app.selected], Row::Group("draftcad".into()), "cursor lands on the folded group");

        app.settings.show_ended = false;
        app.start_search();
        app.edit_search(|q| q.push_str("sess"));
        assert_eq!(shown_sessions(&app), ["a"], "hidden ended sessions stay hidden");
        app.edit_search(|q| q.push_str("agentdeck"));
        assert!(shown_sessions(&app).is_empty());
    }
}
