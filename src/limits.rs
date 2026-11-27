//! Plan usage limits, from the cache Claude Code keeps in `~/.claude.json`
//! (`cachedUsageUtilization`, the data behind `/usage`). It's an internal,
//! undocumented field: parse leniently and treat a missing one as "unknown".
//!
//! The documented alternative is the `rate_limits` field of the statusline
//! JSON; switch to that if this cache ever goes away.

use serde::Deserialize;
use std::path::PathBuf;

const HOUR_MS: i64 = 3_600_000;

#[derive(Debug, Clone, Copy)]
pub struct Window {
    /// Percent of the limit used, as of `fetched_at`.
    pub percent: f64,
    /// Percent attributable to Claude Code (weekly breakdown); falls back to `percent`.
    pub cc_percent: f64,
    pub start: i64,
    pub resets_at: i64,
}

#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub fetched_at: i64,
    pub five_hour: Option<Window>,
    pub weekly: Option<Window>,
}

#[derive(Deserialize)]
struct ClaudeJson {
    #[serde(rename = "cachedUsageUtilization")]
    cached: Option<Cached>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Cached {
    fetched_at_ms: i64,
    utilization: Utilization,
}

#[derive(Deserialize)]
struct Utilization {
    five_hour: Option<RawWindow>,
    seven_day: Option<RawWindow>,
    seven_day_breakdown: Option<Breakdown>,
}

#[derive(Deserialize)]
struct RawWindow {
    utilization: Option<f64>,
    resets_at: Option<String>,
}

#[derive(Deserialize)]
struct Breakdown {
    #[serde(default)]
    rows: Vec<BreakdownRow>,
}

#[derive(Deserialize)]
struct BreakdownRow {
    key: String,
    percent_of_limit: Option<f64>,
}

fn path() -> PathBuf {
    match std::env::var_os("CLAUDE_CONFIG_DIR") {
        Some(d) => PathBuf::from(d).join(".claude.json"),
        None => PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".claude.json"),
    }
}

fn window(raw: Option<RawWindow>, length_ms: i64, cc_percent: Option<f64>) -> Option<Window> {
    let raw = raw?;
    let resets_at = raw.resets_at?.parse::<jiff::Timestamp>().ok()?.as_millisecond();
    let percent = raw.utilization?;
    Some(Window { percent, cc_percent: cc_percent.unwrap_or(percent), start: resets_at - length_ms, resets_at })
}

pub fn read() -> Option<Limits> {
    let text = std::fs::read_to_string(path()).ok()?;
    let c = serde_json::from_str::<ClaudeJson>(&text).ok()?.cached?;
    let u = c.utilization;
    let cc_weekly = u
        .seven_day_breakdown
        .and_then(|b| b.rows.into_iter().find(|r| r.key == "claude_code"))
        .and_then(|r| r.percent_of_limit);
    Some(Limits {
        fetched_at: c.fetched_at_ms,
        five_hour: window(u.five_hour, 5 * HOUR_MS, None),
        weekly: window(u.seven_day, 7 * 24 * HOUR_MS, cc_weekly),
    })
}

/// Converts API-equivalent dollars into percentage points of one window.
///
/// Calibrated from the snapshot: Claude Code spend between the window start and
/// `fetched_at` produced `cc_percent`, which gives a $ per point rate. Spend
/// after the snapshot is extrapolated with the same rate, so "now" estimates
/// keep moving between `/usage` refreshes.
#[derive(Debug, Clone, Copy)]
pub struct Attribution {
    pub window: Window,
    /// None when there is too little data to calibrate (fresh window, 0%).
    pub dollars_per_point: Option<f64>,
    /// Estimated percent used right now (snapshot + extrapolated spend).
    pub estimate_now: Option<f64>,
}

impl Attribution {
    pub fn new(window: Window, fetched_at: i64, now: i64, spend: impl Fn(i64, i64) -> f64) -> Option<Self> {
        if now >= window.resets_at {
            return None; // window rolled over; wait for a fresh snapshot
        }
        let calibrated = spend(window.start, fetched_at.min(now));
        let dollars_per_point = (fetched_at > window.start && window.cc_percent >= 1.0 && calibrated > 0.0)
            .then(|| calibrated / window.cc_percent);
        let estimate_now = dollars_per_point.map(|r| window.percent + spend(fetched_at, now) / r);
        Some(Self { window, dollars_per_point, estimate_now })
    }

    pub fn points(&self, dollars: f64) -> Option<f64> {
        self.dollars_per_point.map(|r| dollars / r)
    }
}
