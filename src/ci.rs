//! CI state per pushed branch, via the `gh` CLI, polled in a background thread.
//!
//! A branch with an open PR shows that PR's check rollup (Actions plus any
//! other checks, e.g. GitGuardian). Without one, it shows the newest GitHub
//! Actions runs on the branch: every workflow's latest run for the newest
//! commit that has runs. That covers pushes to `main` and manually dispatched
//! workflows alike.
//!
//! These are network calls against the GitHub API, so they're rationed: a
//! branch is re-checked every 20s while something is still running, otherwise
//! every 2 minutes. Repos `gh` can't handle (no GitHub remote, not logged in)
//! are retried rarely and simply show nothing.

use serde_json::Value;
use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const PENDING_INTERVAL: Duration = Duration::from_secs(20);
const SETTLED_INTERVAL: Duration = Duration::from_secs(120);
const ERROR_INTERVAL: Duration = Duration::from_secs(600);

/// Ordered by severity: the worst check decides the overall state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum CheckState {
    /// Skipped, cancelled, neutral.
    Neutral,
    Success,
    Pending,
    Failure,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Check {
    pub name: String,
    pub state: CheckState,
    /// e.g. `workflow_dispatch`, for Actions runs.
    pub event: Option<String>,
    /// The run / check page.
    pub url: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Pr {
    pub number: u64,
    /// OPEN / MERGED / CLOSED
    pub state: String,
    pub url: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CiStatus {
    pub pr: Option<Pr>,
    /// Commit the checks ran on.
    pub sha: Option<String>,
    pub checks: Vec<Check>,
    /// The checks are the PR's rollup (else: Actions runs on the branch).
    pub from_pr: bool,
    pub fetched: Instant,
}

impl CiStatus {
    pub fn overall(&self) -> Option<CheckState> {
        self.checks.iter().map(|c| c.state).max()
    }

    /// The one link worth following: the open PR, else the worst check.
    pub fn link(&self) -> Option<&str> {
        if let Some(pr) = self.pr.as_ref().filter(|p| p.state == "OPEN") {
            return Some(&pr.url);
        }
        // rev: max_by_key keeps the last of equals, we want the first listed
        let worst = self.checks.iter().rev().filter(|c| c.url.is_some()).max_by_key(|c| c.state)?;
        worst.url.as_deref()
    }

    pub fn count(&self, st: CheckState) -> usize {
        self.checks.iter().filter(|c| c.state == st).count()
    }
}

fn run_state(status: &str, conclusion: &str) -> CheckState {
    if !status.eq_ignore_ascii_case("completed") {
        return CheckState::Pending;
    }
    match conclusion.to_ascii_lowercase().as_str() {
        "success" => CheckState::Success,
        "failure" | "timed_out" | "startup_failure" | "action_required" | "error" => CheckState::Failure,
        _ => CheckState::Neutral,
    }
}

fn url_of(v: &Value, k: &str) -> Option<String> {
    Some(str_of(v, k).to_string()).filter(|u| !u.is_empty())
}

fn str_of<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or("")
}

/// One entry of a PR's `statusCheckRollup`: a CheckRun or a commit StatusContext.
fn rollup_check(v: &Value) -> Check {
    if str_of(v, "__typename") == "StatusContext" {
        let state = match str_of(v, "state").to_ascii_uppercase().as_str() {
            "SUCCESS" => CheckState::Success,
            "FAILURE" | "ERROR" => CheckState::Failure,
            _ => CheckState::Pending,
        };
        return Check { name: str_of(v, "context").to_string(), state, event: None, url: url_of(v, "targetUrl") };
    }
    let name = match (str_of(v, "workflowName"), str_of(v, "name")) {
        ("", n) => n.to_string(),
        (w, n) if w == n => n.to_string(),
        (w, n) => format!("{w} / {n}"),
    };
    Check { name, state: run_state(str_of(v, "status"), str_of(v, "conclusion")), event: None, url: url_of(v, "detailsUrl") }
}

/// `gh pr list --json number,state,url,headRefOid,statusCheckRollup`: an open
/// PR wins, else the newest one (gh lists newest first).
fn parse_prs(json: &str) -> Option<(Pr, Option<String>, Vec<Check>)> {
    let prs: Vec<Value> = serde_json::from_str(json).ok()?;
    let pr = prs.iter().find(|p| str_of(p, "state") == "OPEN").or(prs.first())?;
    let checks = pr
        .get("statusCheckRollup")
        .and_then(Value::as_array)
        .map(|a| a.iter().map(rollup_check).collect())
        .unwrap_or_default();
    let sha = Some(str_of(pr, "headRefOid").to_string()).filter(|s| !s.is_empty());
    Some((
        Pr {
            number: pr.get("number").and_then(Value::as_u64)?,
            state: str_of(pr, "state").to_string(),
            url: str_of(pr, "url").to_string(),
        },
        sha,
        checks,
    ))
}

/// `gh run list --json workflowName,status,conclusion,headSha,event`, newest
/// first: the latest run of each workflow on the newest commit.
fn parse_runs(json: &str) -> (Option<String>, Vec<Check>) {
    let runs: Vec<Value> = serde_json::from_str(json).unwrap_or_default();
    let Some(sha) = runs.first().map(|r| str_of(r, "headSha").to_string()) else { return (None, vec![]) };
    let mut checks: Vec<Check> = vec![];
    for r in runs.iter().filter(|r| str_of(r, "headSha") == sha) {
        let name = str_of(r, "workflowName");
        if checks.iter().any(|c| c.name == name) {
            continue; // an older run of the same workflow (re-run, second dispatch)
        }
        checks.push(Check {
            name: name.to_string(),
            state: run_state(str_of(r, "status"), str_of(r, "conclusion")),
            event: Some(str_of(r, "event").to_string()).filter(|e| !e.is_empty() && e != "push" && e != "pull_request"),
            url: url_of(r, "url"),
        });
    }
    (Some(sha), checks)
}

fn gh(dir: &PathBuf, args: &[&str]) -> Option<String> {
    let o = Command::new("gh")
        .current_dir(dir)
        .args(args)
        .env("GH_PROMPT_DISABLED", "1")
        .env("NO_COLOR", "1")
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    Some(String::from_utf8_lossy(&o.stdout).into_owned())
}

/// `None`: gh failed (not GitHub, offline, not logged in).
fn fetch(key: &CiKey) -> Option<CiStatus> {
    let prs = gh(
        &key.dir,
        &["pr", "list", "--head", &key.branch, "--state", "all", "--limit", "5", "--json", "number,state,url,headRefOid,statusCheckRollup"],
    )?;
    let mut st = CiStatus { pr: None, sha: None, checks: vec![], from_pr: false, fetched: Instant::now() };
    if let Some((pr, sha, checks)) = parse_prs(&prs) {
        let open = pr.state == "OPEN";
        (st.pr, st.sha, st.checks, st.from_pr) = (Some(pr), sha, checks, true);
        if open {
            return Some(st);
        }
        // merged / closed: keep its rollup only if the branch has no runs
    }
    let runs = gh(
        &key.dir,
        &["run", "list", "--branch", &key.branch, "--limit", "20", "--json", "workflowName,status,conclusion,headSha,event,url"],
    )?;
    let (sha, checks) = parse_runs(&runs);
    if !checks.is_empty() {
        (st.sha, st.checks, st.from_pr) = (sha, checks, false);
    }
    Some(st)
}

/// One branch on one repo's remote. `dir` is any checkout of the repo (gh
/// finds the GitHub repo from its remotes).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CiKey {
    pub repo: PathBuf,
    pub branch: String,
    pub dir: PathBuf,
}

impl CiKey {
    fn id(&self) -> (PathBuf, String) {
        (self.repo.clone(), self.branch.clone())
    }
}

struct Entry {
    status: Option<CiStatus>,
    next: Instant,
}

#[derive(Clone, Default)]
pub struct CiWatcher {
    wanted: Arc<Mutex<Vec<CiKey>>>,
    results: Arc<Mutex<HashMap<(PathBuf, String), Entry>>>,
}

impl CiWatcher {
    pub fn spawn() -> Self {
        let w = Self::default();
        let bg = w.clone();
        std::thread::spawn(move || loop {
            let keys = bg.wanted.lock().unwrap().clone();
            let now = Instant::now();
            let due: Vec<CiKey> = {
                let r = bg.results.lock().unwrap();
                keys.into_iter().filter(|k| r.get(&k.id()).is_none_or(|e| e.next <= now)).collect()
            };
            for k in due {
                let st = fetch(&k);
                let wait = match &st {
                    None => ERROR_INTERVAL,
                    Some(st) if st.count(CheckState::Pending) > 0 => PENDING_INTERVAL,
                    Some(_) => SETTLED_INTERVAL,
                };
                bg.results.lock().unwrap().insert(k.id(), Entry { status: st, next: Instant::now() + wait });
            }
            std::thread::sleep(Duration::from_secs(1));
        });
        w
    }

    /// Branches to keep polling (the ones currently in the tree).
    pub fn watch(&self, mut keys: Vec<CiKey>) {
        keys.sort();
        keys.dedup_by(|a, b| a.id() == b.id());
        *self.wanted.lock().unwrap() = keys;
    }

    pub fn get(&self, repo: &std::path::Path, branch: &str) -> Option<CiStatus> {
        self.results.lock().unwrap().get(&(repo.to_path_buf(), branch.to_string())).and_then(|e| e.status.clone())
    }

    /// Re-check everything on the next pass (`r`).
    pub fn poke(&self) {
        let now = Instant::now();
        for e in self.results.lock().unwrap().values_mut() {
            e.next = e.next.min(now);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_take_latest_commit_and_latest_run_per_workflow() {
        let json = r#"[
            {"workflowName":"Rust Release","status":"completed","conclusion":"failure","headSha":"cb91","event":"workflow_dispatch","url":"https://r/1"},
            {"workflowName":"Rust","status":"in_progress","conclusion":"","headSha":"cb91","event":"push"},
            {"workflowName":"Ubuntu","status":"completed","conclusion":"success","headSha":"cb91","event":"push"},
            {"workflowName":"Rust","status":"completed","conclusion":"failure","headSha":"cb91","event":"push"},
            {"workflowName":"Windows","status":"completed","conclusion":"success","headSha":"6adf","event":"push"}
        ]"#;
        let (sha, checks) = parse_runs(json);
        assert_eq!(sha.as_deref(), Some("cb91"));
        let names: Vec<_> = checks.iter().map(|c| (c.name.as_str(), c.state)).collect();
        assert_eq!(
            names,
            [("Rust Release", CheckState::Failure), ("Rust", CheckState::Pending), ("Ubuntu", CheckState::Success)]
        );
        assert_eq!(checks[0].event.as_deref(), Some("workflow_dispatch"));
        assert_eq!(checks[1].event, None);
        assert_eq!(checks[0].url.as_deref(), Some("https://r/1"));
    }

    #[test]
    fn no_runs() {
        assert_eq!(parse_runs("[]"), (None, vec![]));
    }

    #[test]
    fn prefers_open_pr_and_reads_rollup() {
        let json = r#"[
            {"number":4,"state":"MERGED","url":"u4","headRefOid":"aa","statusCheckRollup":[]},
            {"number":5,"state":"OPEN","url":"u5","headRefOid":"bb","statusCheckRollup":[
                {"__typename":"CheckRun","name":"build","workflowName":"CI","status":"COMPLETED","conclusion":"SUCCESS","detailsUrl":"https://d"},
                {"__typename":"CheckRun","name":"GitGuardian","workflowName":"","status":"IN_PROGRESS","conclusion":""},
                {"__typename":"StatusContext","context":"ci/legacy","state":"ERROR"}
            ]}
        ]"#;
        let (pr, sha, checks) = parse_prs(json).unwrap();
        assert_eq!(checks[0].url.as_deref(), Some("https://d"));
        assert_eq!(checks[1].url, None);
        assert_eq!((pr.number, sha.as_deref()), (5, Some("bb")));
        let got: Vec<_> = checks.iter().map(|c| (c.name.as_str(), c.state)).collect();
        assert_eq!(
            got,
            [("CI / build", CheckState::Success), ("GitGuardian", CheckState::Pending), ("ci/legacy", CheckState::Failure)]
        );
    }

    #[test]
    fn overall_is_worst() {
        let c = |state| Check { name: String::new(), state, event: None, url: None };
        let st = |checks| CiStatus { pr: None, sha: None, checks, from_pr: false, fetched: Instant::now() };
        assert_eq!(st(vec![]).overall(), None);
        assert_eq!(st(vec![c(CheckState::Success), c(CheckState::Neutral)]).overall(), Some(CheckState::Success));
        assert_eq!(st(vec![c(CheckState::Pending), c(CheckState::Failure)]).overall(), Some(CheckState::Failure));
    }
}
