#![allow(dead_code)] // schema types: fields kept for completeness
//! Serde types for Claude Code session transcripts:
//! `~/.claude/projects/<cwd with / and . replaced by ->/<session-id>.jsonl`
//! plus subagents at `.../<session-id>/subagents/agent-*.jsonl`.
//!
//! The format is internal and changes between versions, so these types are
//! deliberately lenient: unknown record types fall into `Record::Unknown`,
//! unknown fields are ignored, and almost everything is `Option`/`default`.

use serde::Deserialize;
use serde_json::Value;

/// One JSONL line.
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum Record {
    User(UserRecord),
    Assistant(AssistantRecord),
    System(SystemRecord),
    /// Auto-generated session title (rewritten as the session evolves; last one wins).
    AiTitle {
        #[serde(rename = "aiTitle")]
        ai_title: String,
    },
    /// Most recent user prompt (truncated) — handy for a one-line dashboard summary.
    LastPrompt {
        #[serde(rename = "lastPrompt", default)]
        last_prompt: Option<String>, // absent on some records
    },
    PermissionMode {
        #[serde(rename = "permissionMode")]
        permission_mode: String,
    },
    /// Session cost snapshot (written by Claude Code itself, apparently on exit/
    /// resume rather than live — use it for finished sessions, sum `usage` for live ones).
    CostState(CostState),
    /// Everything else: attachment, api-request, file-history-snapshot,
    /// mode, session-owner, tools-used, data-flow-records, ...
    #[serde(other)]
    Unknown,
}

/// Fields shared by user/assistant/system records.
#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct Envelope {
    pub uuid: Option<String>,
    pub parent_uuid: Option<String>,
    pub session_id: Option<String>,
    /// RFC 3339, e.g. "2026-11-27T10:12:03.123Z". Lexically sortable; parse with
    /// chrono/jiff if you need arithmetic.
    pub timestamp: Option<String>,
    pub cwd: Option<String>,
    pub git_branch: Option<String>,
    /// true for records belonging to a subagent conversation.
    pub is_sidechain: bool,
    /// Injected context (reminders, command output), not something a human typed.
    pub is_meta: Option<bool>,
    pub version: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserRecord {
    #[serde(flatten)]
    pub env: Envelope,
    pub message: UserMessage,
    /// Structured tool result (shape depends on the tool) — keep as Value.
    pub tool_use_result: Option<Value>,
    /// e.g. "typed", "suggestion_accepted".
    pub prompt_source: Option<String>,
    pub origin: Option<Origin>,
}

#[derive(Debug, Deserialize)]
pub struct Origin {
    /// "human", ...
    pub kind: String,
}

#[derive(Debug, Deserialize)]
pub struct UserMessage {
    pub content: UserContent,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub enum UserContent {
    /// A plain typed prompt.
    Text(String),
    /// Usually tool_result blocks (sometimes text/image).
    Blocks(Vec<ContentBlock>),
}

/// NOTE: Claude Code writes ONE record PER CONTENT BLOCK of an API response.
/// A response with thinking + text + tool_use becomes three records that share
/// `message.id` and carry the *same* `usage`. Dedupe by `message.id` before
/// summing tokens.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssistantRecord {
    #[serde(flatten)]
    pub env: Envelope,
    pub request_id: Option<String>,
    pub message: AssistantMessage,
}

#[derive(Debug, Deserialize)]
pub struct AssistantMessage {
    /// "msg_..." — the API message id, shared across split records.
    pub id: String,
    pub model: Option<String>,
    #[serde(default)]
    pub content: Vec<ContentBlock>,
    /// "end_turn" | "tool_use" | "max_tokens" | "stop_sequence" | "pause_turn" | ...
    pub stop_reason: Option<String>,
    pub usage: Option<Usage>,
}

#[derive(Debug, Deserialize, Default, Clone, Copy)]
#[serde(default)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_creation_input_tokens: u64,
    pub cache_read_input_tokens: u64,
    /// Split of `cache_creation_input_tokens` by TTL (1h writes cost more).
    pub cache_creation: Option<CacheCreation>,
    pub speed: Option<Speed>,
}

#[derive(Debug, Deserialize, Default, Clone, Copy)]
#[serde(default)]
pub struct CacheCreation {
    pub ephemeral_5m_input_tokens: u64,
    pub ephemeral_1h_input_tokens: u64,
}

#[derive(Debug, Deserialize, Clone, Copy, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Speed {
    Standard,
    Fast,
    #[serde(other)]
    Other,
}

impl Usage {
    /// Tokens in the context window for this request (≈ context fill).
    pub fn context_tokens(&self) -> u64 {
        self.input_tokens + self.cache_creation_input_tokens + self.cache_read_input_tokens
    }
}

impl std::ops::AddAssign for Usage {
    fn add_assign(&mut self, o: Self) {
        self.input_tokens += o.input_tokens;
        self.output_tokens += o.output_tokens;
        self.cache_creation_input_tokens += o.cache_creation_input_tokens;
        self.cache_read_input_tokens += o.cache_read_input_tokens;
    }
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentBlock {
    Text {
        text: String,
    },
    Thinking {
        #[serde(default)]
        thinking: String,
    },
    RedactedThinking {},
    ToolUse {
        id: String,
        name: String,
        #[serde(default)]
        input: Value,
    },
    ToolResult {
        tool_use_id: String,
        #[serde(default)]
        content: ToolResultContent,
        #[serde(default)]
        is_error: bool,
    },
    Image {},
    #[serde(other)]
    Other,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub enum ToolResultContent {
    Text(String),
    /// [{type:"text",text}, {type:"image",...}, ...]
    Blocks(Vec<Value>),
}

impl Default for ToolResultContent {
    fn default() -> Self {
        ToolResultContent::Text(String::new())
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemRecord {
    #[serde(flatten)]
    pub env: Envelope,
    /// e.g. "turn_duration", "compact_boundary", "api_error", ...
    pub subtype: Option<String>,
    pub content: Option<String>,
    pub level: Option<String>,
    /// Present on "turn_duration": wall time of the finished turn.
    pub duration_ms: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CostState {
    #[serde(rename = "totalCostUSD")]
    pub total_cost_usd: f64,
    #[serde(default)]
    pub total_lines_added: u64,
    #[serde(default)]
    pub total_lines_removed: u64,
    /// Wall-clock ms.
    #[serde(default)]
    pub total_duration: u64,
    /// Per-model breakdown (inputTokens, outputTokens, costUSD, ...).
    #[serde(default)]
    pub model_usage: std::collections::HashMap<String, Value>,
}
