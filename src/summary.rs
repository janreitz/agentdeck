//! Fold a transcript into what a dashboard row needs, incrementally.

use crate::transcript::*;
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};

#[derive(Debug, Default)]
pub struct SessionSummary {
    pub title: Option<String>,
    pub last_prompt: Option<String>,
    pub permission_mode: Option<String>,
    pub model: Option<String>,
    pub git_branch: Option<String>,
    pub cwd: Option<String>,
    pub last_activity: Option<String>,
    /// Summed over unique API messages in this file. Subagents live in
    /// `<session>/subagents/agent-*.jsonl`: tail those too and add them up.
    pub usage: Usage,
    /// Context size of the most recent request.
    pub context_tokens: u64,
    pub last_text: Option<String>,
    /// Tool calls issued but without a result yet: running, or waiting on a permission prompt.
    pub pending_tools: HashMap<String, String>, // tool_use_id -> tool name
    pub last_stop_reason: Option<String>,
    pub cost: Option<CostState>,
    /// Latest "recap" (`system`/`away_summary`) Claude Code wrote for this session.
    pub recap: Option<Recap>,
    /// (unix ms, API-equivalent $) per unique API message, in file order.
    pub spend: Vec<(i64, f64)>,
    pub parse_errors: usize,
    seen_msg_ids: HashSet<String>,
}

#[derive(Debug, PartialEq)]
pub enum Activity {
    /// Tool call(s) outstanding — running, or blocked on permission. Combine with
    /// the Notification hook / `claude agents --json` status to tell which.
    InTool(Vec<String>),
    /// Model's turn finished — waiting for you.
    TurnDone,
    /// Mid-turn (thinking/streaming) or unknown.
    Working,
}

impl SessionSummary {
    pub fn apply(&mut self, rec: Record) {
        match rec {
            Record::AiTitle { ai_title } => self.title = Some(ai_title),
            Record::LastPrompt { last_prompt } => {
                if last_prompt.is_some() {
                    self.last_prompt = last_prompt
                }
            }
            Record::PermissionMode { permission_mode } => {
                self.permission_mode = Some(permission_mode)
            }
            Record::Assistant(a) => {
                self.touch(&a.env);
                self.bump_recap();
                let m = a.message;
                // Claude Code writes model "<synthetic>" for locally generated
                // messages (interrupts, API errors) with zero usage: don't let
                // them reset model/context.
                let synthetic = m.model.as_deref() == Some("<synthetic>");
                if !synthetic {
                    self.model = m.model;
                }
                self.last_stop_reason = m.stop_reason;
                if !synthetic && self.seen_msg_ids.insert(m.id) {
                    if let Some(u) = m.usage {
                        self.usage += u;
                        self.context_tokens = u.context_tokens();
                        let ts = a.env.timestamp.as_deref().and_then(|t| t.parse::<jiff::Timestamp>().ok());
                        if let Some(ts) = ts {
                            let model = self.model.as_deref().unwrap_or_default();
                            self.spend.push((ts.as_millisecond(), crate::pricing::cost(model, &u)));
                        }
                    }
                }
                for b in m.content {
                    match b {
                        ContentBlock::Text { text } => self.last_text = Some(text),
                        ContentBlock::ToolUse { id, name, .. } => {
                            self.pending_tools.insert(id, name);
                        }
                        _ => {}
                    }
                }
            }
            Record::User(u) => {
                self.touch(&u.env);
                self.bump_recap();
                if let UserContent::Blocks(blocks) = u.message.content {
                    for b in blocks {
                        if let ContentBlock::ToolResult { tool_use_id, .. } = b {
                            self.pending_tools.remove(&tool_use_id);
                        }
                    }
                }
            }
            Record::System(s) => {
                self.touch(&s.env);
                if s.subtype.as_deref() == Some("away_summary") {
                    if let Some(text) = s.content.as_deref().map(clean_recap).filter(|t| !t.is_empty()) {
                        self.recap = Some(Recap { text, timestamp: s.env.timestamp.clone(), messages_since: 0 });
                    }
                }
            }
            Record::CostState(c) => self.cost = Some(c),
            Record::Unknown => {}
        }
    }

    fn bump_recap(&mut self) {
        if let Some(r) = &mut self.recap {
            r.messages_since += 1;
        }
    }

    fn touch(&mut self, env: &Envelope) {
        if let Some(ts) = &env.timestamp {
            self.last_activity = Some(ts.clone());
        }
        if self.cwd.is_none() {
            self.cwd = env.cwd.clone();
        }
        if let Some(b) = &env.git_branch {
            self.git_branch = Some(b.clone());
        }
    }

    pub fn activity(&self) -> Activity {
        if !self.pending_tools.is_empty() {
            Activity::InTool(self.pending_tools.values().cloned().collect())
        } else if self.last_stop_reason.as_deref() == Some("end_turn") {
            Activity::TurnDone
        } else {
            Activity::Working
        }
    }
}

/// Tails a transcript file: call `poll()` on inotify events (or a timer).
pub struct TranscriptTail {
    pub path: PathBuf,
    offset: u64,
    pub summary: SessionSummary,
}

impl TranscriptTail {
    pub fn new(path: impl AsRef<Path>) -> Self {
        Self { path: path.as_ref().into(), offset: 0, summary: SessionSummary::default() }
    }

    /// Reads newly appended *complete* lines. A half-written trailing line is
    /// left for the next poll.
    pub fn poll(&mut self) -> std::io::Result<()> {
        let mut f = std::fs::File::open(&self.path)?;
        if f.metadata()?.len() < self.offset {
            // truncated/rewritten: start over
            self.offset = 0;
            self.summary = SessionSummary::default();
        }
        f.seek(SeekFrom::Start(self.offset))?;
        let mut r = BufReader::new(f);
        let mut line = String::new();
        loop {
            line.clear();
            let n = r.read_line(&mut line)?;
            if n == 0 || !line.ends_with('\n') {
                break;
            }
            self.offset += n as u64;
            match serde_json::from_str::<Record>(&line) {
                Ok(rec) => self.summary.apply(rec),
                Err(_) => self.summary.parse_errors += 1,
            }
        }
        Ok(())
    }
}

impl SessionSummary {
    /// API-equivalent $ spent in `[from, to)` (unix ms).
    pub fn spend_between(&self, from: i64, to: i64) -> f64 {
        self.spend.iter().filter(|(t, _)| *t >= from && *t < to).map(|(_, c)| c).sum()
    }
}

#[derive(Debug, Clone)]
pub struct Recap {
    pub text: String,
    pub timestamp: Option<String>,
    /// User/assistant records written after the recap: > 0 means it's out of date.
    pub messages_since: usize,
}

/// Drops the trailing "(turn off recaps in /config)" hint.
fn clean_recap(s: &str) -> String {
    let s = s.trim();
    match s.rfind(" (turn off recaps") {
        Some(i) if s.ends_with(')') => s[..i].trim_end().to_string(),
        _ => s.to_string(),
    }
}
