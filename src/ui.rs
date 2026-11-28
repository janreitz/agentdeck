use crate::app::{App, Confirm, Grouping, LaunchForm, Mode, Row, Session, Status, FIELDS, MODEL_FIELD};
use crate::ci::{CheckState, CiStatus};
use crate::git::GitState;
use crate::limits::Attribution;
use crate::sources::ago;
use crate::summary::Activity;
use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style, Stylize},
    text::{Line, Span, Text},
    widgets::{Block, Clear, List, ListItem, ListState, Paragraph, Wrap},
    Frame,
};

fn status_style(s: Status) -> (&'static str, Style) {
    match s {
        Status::NotStarted => ("?", Style::new().fg(Color::Magenta).add_modifier(Modifier::BOLD)),
        Status::NeedsApproval => ("!", Style::new().fg(Color::Red).add_modifier(Modifier::BOLD)),
        Status::Idle => ("●", Style::new().fg(Color::Yellow)),
        Status::Busy => ("◐", Style::new().fg(Color::Green)),
        Status::Ended => ("○", Style::new().fg(Color::DarkGray)),
    }
}

fn tokens(n: u64) -> String {
    match n {
        0..1000 => n.to_string(),
        1000..1_000_000 => format!("{:.0}k", n as f64 / 1e3),
        _ => format!("{:.1}M", n as f64 / 1e6),
    }
}

pub fn draw(f: &mut Frame, app: &App) {
    let [header, main, footer] =
        Layout::vertical([Constraint::Length(1), Constraint::Min(1), Constraint::Length(1)]).areas(f.area());
    draw_limits(f, app, header);
    let [left, right] = Layout::horizontal([Constraint::Percentage(45), Constraint::Percentage(55)]).areas(main);
    draw_tree(f, app, left);
    draw_detail(f, app, right);
    draw_footer(f, app, footer);
    match &app.mode {
        Mode::Normal | Mode::Search { .. } => {}
        Mode::PickRepo { filter, selected } => draw_picker(f, app, filter, *selected),
        Mode::Launch(form) => draw_form(f, form),
        Mode::Confirm(c) => draw_confirm(f, c),
    }
}

fn centered(area: Rect, w: u16, h: u16) -> Rect {
    let w = w.min(area.width);
    let h = h.min(area.height);
    Rect { x: area.x + (area.width - w) / 2, y: area.y + (area.height - h) / 2, width: w, height: h }
}

fn draw_picker(f: &mut Frame, app: &App, filter: &str, selected: usize) {
    let area = centered(f.area(), 60, 20);
    f.render_widget(Clear, area);
    let block = Block::bordered().title(" new session · pick a repo ").title_bottom(
        Line::from(" type to filter  ↑↓ move  ⏎ choose  esc cancel ").dark_gray().centered(),
    );
    let inner = block.inner(area);
    f.render_widget(block, area);
    let [input, list] = Layout::vertical([Constraint::Length(2), Constraint::Min(1)]).areas(inner);
    f.render_widget(Paragraph::new(Line::from(vec![Span::raw("› ").cyan(), Span::raw(filter.to_string()), Span::raw("▏").dark_gray()])), input);
    let items: Vec<ListItem> = app
        .filtered_repos(filter)
        .into_iter()
        .map(|r| {
            let path = r.root.display().to_string();
            let home = std::env::var("HOME").unwrap_or_default();
            let short = path.strip_prefix(&home).map(|p| format!("~{p}")).unwrap_or(path);
            ListItem::new(Line::from(vec![Span::raw(r.name.clone()).bold(), Span::raw(format!("  {short}")).dark_gray()]))
        })
        .collect();
    let empty = items.is_empty();
    let l = List::new(items).highlight_style(Style::new().bg(Color::DarkGray).add_modifier(Modifier::BOLD));
    let mut st = ListState::default().with_selected((!empty).then_some(selected));
    f.render_stateful_widget(l, list, &mut st);
}

fn draw_form(f: &mut Frame, form: &LaunchForm) {
    let area = centered(f.area(), 72, 15);
    f.render_widget(Clear, area);
    let block = Block::bordered()
        .title(format!(" new session in {} ", form.repo.name))
        .title_bottom(Line::from(" tab next field  ⏎ launch  esc back ").dark_gray().centered());
    let dir = form.fields[0].replace('/', "-");
    let hints = [
        format!("branch + worktree .claude/worktrees/{}", if dir.is_empty() { "<name>" } else { &dir }),
        "start point for the new branch".to_string(),
        "←/→ to change; \"default\" passes no --model".to_string(),
        "optional; sent as the first message".to_string(),
    ];
    let mut lines = vec![Line::raw("")];
    for (i, label) in FIELDS.iter().enumerate() {
        let focused = i == form.focus;
        let marker = if focused { Span::raw("› ").cyan() } else { Span::raw("  ") };
        let mut spans = vec![marker, Span::raw(format!("{label:<8}")).dark_gray()];
        if i == MODEL_FIELD {
            let m = &form.fields[i];
            let value = if m.is_empty() { Span::raw("default").dark_gray() } else { Span::raw(m.clone()) };
            let arrow = |a: &'static str| if focused { Span::raw(a).cyan() } else { Span::raw("  ") };
            spans.extend([arrow("‹ "), if focused { value.bold() } else { value }, arrow(" ›")]);
        } else {
            let mut value = Span::raw(form.fields[i].clone());
            if focused {
                value = value.bold();
            }
            spans.push(value);
            if focused {
                spans.push(Span::raw("▏").dark_gray());
            }
        }
        lines.push(Line::from(spans));
        lines.push(Line::from(format!("          {}", hints[i])).dark_gray());
    }
    lines.push(Line::raw(""));
    if let Some(e) = &form.error {
        lines.push(Line::from(format!("  {e}")).red());
    } else {
        lines.push(Line::from("  opens a new tmux window in this session; claude starts there").dark_gray());
    }
    f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }).block(block), area);
}

fn draw_confirm(f: &mut Frame, c: &Confirm) {
    let h = c.lines.len() as u16 + 4;
    let area = centered(f.area(), 72, h);
    f.render_widget(Clear, area);
    let block = Block::bordered()
        .title(c.title.clone())
        .title_bottom(Line::from(" y / ⏎ confirm  n / esc cancel ").dark_gray().centered());
    let mut lines = vec![Line::raw("")];
    for (text, warn) in &c.lines {
        lines.push(if *warn { Line::from(format!(" ! {text}")).red().bold() } else { Line::from(format!(" · {text}")) });
    }
    f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }).block(block), area);
}

/// "1.2%" / "12%" / "" for contributions too small to matter.
fn pct(p: Option<f64>) -> String {
    match p {
        Some(p) if p >= 10.0 => format!("{p:.0}%"),
        Some(p) if p >= 0.05 => format!("{p:.1}%"),
        Some(_) => "·".into(),
        None => String::new(),
    }
}

const GIT_COL: usize = 9;

/// Compact working-tree state, right-aligned in a fixed column:
/// `±3` changed/untracked files, `↑2` unpushed, `↓1` behind upstream,
/// `∅` branch has no upstream, `✓` clean and in sync.
fn git_spans(g: Option<&GitState>) -> Vec<Span<'static>> {
    let Some(g) = g else { return vec![Span::raw(" ".repeat(GIT_COL))] };
    let mut parts: Vec<Span<'static>> = vec![];
    if g.dirty() {
        parts.push(Span::raw(format!("±{}", g.changed + g.untracked)).yellow());
    }
    if g.upstream.is_none() {
        parts.push(Span::raw("∅").magenta());
    } else {
        if g.ahead > 0 {
            parts.push(Span::raw(format!("↑{}", g.ahead)).green());
        }
        if g.behind > 0 {
            parts.push(Span::raw(format!("↓{}", g.behind)).red());
        }
    }
    if parts.is_empty() {
        parts.push(Span::raw("✓").dark_gray());
    }
    let mut spaced = vec![];
    for (i, p) in parts.into_iter().enumerate() {
        if i > 0 {
            spaced.push(Span::raw(" "));
        }
        spaced.push(p);
    }
    let w: usize = spaced.iter().map(|p| p.width()).sum();
    let mut out = vec![Span::raw(" ".repeat(GIT_COL.saturating_sub(w)))];
    out.extend(spaced);
    out
}

const CI_COL: usize = 6;

fn check_style(st: CheckState) -> (&'static str, Style) {
    match st {
        CheckState::Failure => ("✗", Style::new().fg(Color::Red).add_modifier(Modifier::BOLD)),
        CheckState::Pending => ("◌", Style::new().fg(Color::Yellow)),
        CheckState::Success => ("✓", Style::new().fg(Color::Green)),
        CheckState::Neutral => ("–", Style::new().fg(Color::DarkGray)),
    }
}

/// `#12✓` (open PR and its checks) or just `✗` (latest runs on the branch),
/// right-aligned in a fixed column.
fn ci_spans(c: Option<&CiStatus>) -> Vec<Span<'static>> {
    let mut parts = vec![];
    if let Some(c) = c {
        if let Some(pr) = c.pr.as_ref().filter(|p| p.state == "OPEN") {
            parts.push(Span::raw(format!("#{}", pr.number)).dark_gray());
        }
        if let Some(st) = c.overall() {
            let (sym, style) = check_style(st);
            parts.push(Span::styled(sym, style));
        }
    }
    let w: usize = parts.iter().map(|p| p.width()).sum();
    let mut out = vec![Span::raw(" ".repeat(CI_COL.saturating_sub(w)))];
    out.extend(parts);
    out
}

/// Fixed-width "5h · week" columns so they line up down the tree.
fn contrib_spans(h5: Option<f64>, wk: Option<f64>) -> Vec<Span<'static>> {
    if h5.is_none() && wk.is_none() {
        return vec![];
    }
    vec![Span::raw(format!("{:>5}", pct(h5))).cyan(), Span::raw(format!(" {:>5}", pct(wk))).blue()]
}

/// Truncates `left` with … so `right` fits flush against the right edge.
fn right_align(left: Vec<Span<'static>>, right: Vec<Span<'static>>, width: usize) -> Line<'static> {
    let rw: usize = right.iter().map(|s| s.width()).sum();
    let budget = width.saturating_sub(rw + 1);
    let mut out = vec![];
    let mut used = 0;
    for sp in left {
        let w = sp.width();
        if used + w <= budget {
            used += w;
            out.push(sp);
        } else {
            let take = budget.saturating_sub(used + 1);
            let text: String = sp.content.chars().take(take).collect();
            used += text.chars().count() + 1;
            out.push(Span::styled(text + "…", sp.style));
            break;
        }
    }
    out.push(Span::raw(" ".repeat(width.saturating_sub(used + rw))));
    out.extend(right);
    Line::from(out)
}

fn bar(percent: f64, width: usize) -> String {
    let filled = ((percent / 100.0) * width as f64).round().clamp(0.0, width as f64) as usize;
    "█".repeat(filled) + &"░".repeat(width - filled)
}

fn local_time(ms: i64, fmt: &str) -> String {
    jiff::Timestamp::from_millisecond(ms)
        .map(|t| t.to_zoned_datetime(jiff::tz::TimeZone::system()).strftime(fmt).to_string())
        .unwrap_or_default()
}

fn limit_spans(label: &'static str, a: &Option<Attribution>, fmt: &str, style: Style) -> Vec<Span<'static>> {
    let Some(a) = a else { return vec![Span::raw(format!("{label} –  ")).dark_gray()] };
    let mut v = vec![
        Span::raw(format!("{label} ")).dark_gray(),
        Span::styled(bar(a.window.percent, 10), style),
        Span::raw(format!(" {:.0}%", a.window.percent)).bold(),
    ];
    if let Some(e) = a.estimate_now.filter(|e| *e - a.window.percent >= 0.5) {
        v.push(Span::raw(format!(" (≈{e:.0}% now)")).dark_gray());
    }
    v.push(Span::raw(format!(" resets {}   ", local_time(a.window.resets_at, fmt))).dark_gray());
    v
}

fn draw_limits(f: &mut Frame, app: &App, area: Rect) {
    let Some(l) = &app.limits else {
        f.render_widget(Paragraph::new(Line::from(" limits: no snapshot in ~/.claude.json yet (run /usage once)").dark_gray()), area);
        return;
    };
    let mut spans = vec![Span::raw(" ")];
    spans.extend(limit_spans("5h", &app.five_hour, "%H:%M", Style::new().cyan()));
    spans.extend(limit_spans("week", &app.weekly, "%a %H:%M", Style::new().blue()));
    let age = std::time::UNIX_EPOCH + std::time::Duration::from_millis(l.fetched_at.max(0) as u64);
    spans.push(Span::raw(format!("snapshot {} old", ago(age))).dark_gray());
    f.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn draw_tree(f: &mut Frame, app: &App, area: Rect) {
    // borders (2) + highlight column ratatui reserves for the selected row (none by default)
    let inner_width = area.width.saturating_sub(2) as usize;
    let items: Vec<ListItem> = app
        .rows
        .iter()
        .map(|row| match row {
            Row::Group(key) => {
                let g = app.group(key);
                let n = g.map_or(0, |g| g.sessions.len());
                let arrow = if app.is_collapsed(key) { "▸" } else { "▾" };
                let mut spans = vec![Span::raw(format!("{arrow} ")), Span::raw(key.clone()).bold(), Span::raw(format!(" ({n})")).dark_gray()];
                if app.settings.grouping == Grouping::Repo {
                    if let Some(g) = g.filter(|g| g.best != Status::Ended) {
                        let (sym, st) = status_style(g.best);
                        spans.push(Span::styled(format!(" {sym}"), st));
                    }
                }
                let (h5, wk) = g.map_or((None, None), |g| {
                    let sum = |pick: fn((Option<f64>, Option<f64>)) -> Option<f64>| {
                        g.sessions.iter().map(|id| pick(app.contribution(&app.sessions[id]))).sum::<Option<f64>>()
                    };
                    (sum(|c| c.0), sum(|c| c.1))
                });
                let mut right = vec![Span::raw(" ".repeat(GIT_COL + CI_COL))];
                right.extend(contrib_spans(h5, wk));
                ListItem::new(right_align(spans, right, inner_width))
            }
            Row::Session(id) => {
                let s = &app.sessions[id];
                let (sym, st) = status_style(s.status());
                let when = s.mtime.map(ago).unwrap_or_default();
                let name_style = if s.live.is_some() { Style::new() } else { Style::new().dark_gray() };
                let (h5, wk) = app.contribution(s);
                let left = vec![
                    Span::raw("  "),
                    Span::styled(format!("{sym} "), st),
                    Span::styled(s.display_name(), name_style),
                    Span::raw(format!(" {when}")).dark_gray(),
                ];
                let ci = app.ci_state(s);
                let mut right = git_spans(app.git_state(s).as_ref());
                right.extend(ci_spans(ci.as_ref()));
                right.extend(contrib_spans(h5, wk));
                let mut lines = vec![right_align(left, right, inner_width)];
                // own line, never truncated: the terminal only links what it sees
                if let Some(url) = ci.as_ref().filter(|_| app.show_links).and_then(CiStatus::link) {
                    lines.push(Line::from(vec![Span::raw("    "), Span::raw(url.to_string()).underlined()]));
                }
                ListItem::new(Text::from(lines))
            }
        })
        .collect();
    let mut title = match app.settings.grouping {
        Grouping::Repo => " sessions · by repo ",
        Grouping::Status => " sessions · by status ",
    }
    .to_string();
    if let Mode::Search { .. } = app.mode {
        let n = app.rows.iter().filter(|r| matches!(r, Row::Session(_))).count();
        let scope = if app.settings.show_ended { "" } else { ", ended hidden" };
        title += &format!("· {n} match{}{scope} ", if n == 1 { "" } else { "es" });
    }
    let list = List::new(items)
        .block(Block::bordered().title(title).title_top(Line::from(vec![
            Span::raw(format!("{:>w$}", "git", w = GIT_COL)).dark_gray(),
            Span::raw(format!("{:>w$}", "ci", w = CI_COL)).dark_gray(),
            Span::raw("   5h").cyan(),
            Span::raw("  week ").blue(),
        ]).right_aligned()))
        .highlight_style(Style::new().bg(Color::DarkGray).add_modifier(Modifier::BOLD));
    let mut state = ListState::default().with_selected(Some(app.selected));
    f.render_stateful_widget(list, area, &mut state);
}

fn kv<'a>(k: &'a str, v: impl Into<String>) -> Line<'a> {
    Line::from(vec![Span::raw(format!("{k:<11}")).dark_gray(), Span::raw(v.into())])
}

fn draw_detail(f: &mut Frame, app: &App, area: Rect) {
    let block = Block::bordered().title(" details ");
    let Some(s) = app.selected_session() else {
        let text = match app.rows.get(app.selected) {
            Some(Row::Group(k)) => {
                let g = app.group(k);
                let n = |st: Status| g.map_or(0, |g| g.sessions.iter().filter(|id| app.sessions[*id].status() == st).count());
                Text::from(vec![
                    Line::from(k.clone()).bold(),
                    Line::raw(""),
                    kv("approval", n(Status::NeedsApproval).to_string()),
                    kv("your turn", n(Status::Idle).to_string()),
                    kv("working", n(Status::Busy).to_string()),
                    kv("ended", n(Status::Ended).to_string()),
                ])
            }
            _ => Text::raw("no sessions"),
        };
        f.render_widget(Paragraph::new(text).block(block), area);
        return;
    };
    f.render_widget(Paragraph::new(detail_text(app, s)).wrap(Wrap { trim: false }).block(block), area);
}

fn detail_text(app: &App, s: &Session) -> Text<'static> {
    let sum = s.tail.as_ref().map(|t| &t.summary);
    let (sym, st) = status_style(s.status());
    let mut lines = vec![
        Line::from(s.display_name()).bold(),
        Line::from(vec![Span::styled(format!("{sym} {}", s.status().label()), st)]),
        Line::raw(""),
    ];
    if let Some(r) = sum.and_then(|s| s.recap.as_ref()) {
        let when = r
            .timestamp
            .as_deref()
            .and_then(|t| t.parse::<jiff::Timestamp>().ok())
            .map(|t| std::time::UNIX_EPOCH + std::time::Duration::from_millis(t.as_millisecond().max(0) as u64))
            .map(|t| format!(" · {} ago", ago(t)))
            .unwrap_or_default();
        let stale = if r.messages_since > 0 { " · session has moved on since" } else { "" };
        lines.push(Line::from(vec![
            Span::raw("recap").yellow().bold(),
            Span::raw(format!("{when}{stale}")).dark_gray(),
        ]));
        lines.push(Line::raw(r.text.clone()).bold());
        lines.push(Line::raw(""));
    }
    lines.extend([
        kv("repo", s.repo.clone()),
        kv("branch", sum.and_then(|s| s.git_branch.clone()).unwrap_or_default()),
        kv("cwd", s.cwd().unwrap_or_default().to_string()),
        kv("session", s.id.clone()),
    ]);
    if let Some(g) = app.git_state(s) {
        let mut v = vec![];
        if g.dirty() {
            v.push(format!("{} changed, {} untracked", g.changed, g.untracked));
        } else {
            v.push("clean".into());
        }
        match &g.upstream {
            Some(u) if g.ahead + g.behind == 0 => v.push(format!("in sync with {u}")),
            Some(u) => v.push(format!("↑{} ↓{} vs {u} (as of last fetch)", g.ahead, g.behind)),
            None => v.push("no upstream (not pushed)".into()),
        }
        lines.push(kv("git", v.join(" · ")));
    }
    if let Some(c) = app.ci_state(s) {
        lines.extend(ci_lines(&c, app.git_state(s).and_then(|g| g.oid), app.show_links));
    }
    if let Some(w) = app.workspace(&s.id) {
        lines.push(kv("worktree", format!("{} (from {})", w.worktree.display(), w.base)));
    }
    if let Some(l) = &s.live {
        let mut v = format!("pid {}", l.pid);
        if let Some(k) = &l.kind {
            v += &format!(", {k}");
        }
        if let Some(t) = &l.tmux {
            v += &format!(", tmux {t}");
        }
        lines.push(kv("process", v));
    }
    if let Some(sum) = sum {
        lines.push(kv("model", sum.model.clone().unwrap_or_default()));
        if let Some(m) = &sum.permission_mode {
            lines.push(kv("perms", m.clone()));
        }
        let mut tok = format!("{} out, {} context", tokens(sum.usage.output_tokens), tokens(sum.context_tokens));
        if let Some(c) = &sum.cost {
            tok += &format!(", ${:.2} (last saved)", c.total_cost_usd);
        }
        lines.push(kv("tokens", tok));
        let (h5, wk) = app.contribution(s);
        let mut lim = vec![];
        if h5.is_some() {
            lim.push(format!("5h {}", pct(h5)));
        }
        if wk.is_some() {
            lim.push(format!("week {}", pct(wk)));
        }
        let subs = match s.subagents.len() {
            0 => String::new(),
            1 => " incl. 1 subagent".into(),
            n => format!(" incl. {n} subagents"),
        };
        lim.push(format!("${:.2} API-equivalent{subs}", s.total_spend()));
        lines.push(kv("limits", lim.join(" · ")));
        if let Activity::InTool(tools) = sum.activity() {
            lines.push(kv("pending", tools.join(", ")));
        }
        if let Some(p) = &sum.last_prompt {
            lines.push(Line::raw(""));
            lines.push(Line::from("last prompt").dark_gray());
            lines.push(Line::raw(p.clone()));
        }
        if let Some(t) = &sum.last_text {
            lines.push(Line::raw(""));
            lines.push(Line::from("last reply").dark_gray());
            lines.extend(t.lines().take(30).map(|l| Line::raw(l.to_string())));
        }
    }
    Text::from(lines)
}

fn short_sha(sha: &str) -> &str {
    &sha[..7.min(sha.len())]
}

fn ci_lines(c: &CiStatus, head: Option<String>, links: bool) -> Vec<Line<'static>> {
    let mut lines = vec![];
    if let Some(pr) = &c.pr {
        lines.push(kv("pr", format!("#{} {} · {}", pr.number, pr.state.to_lowercase(), pr.url)));
    }
    if c.checks.is_empty() {
        lines.push(kv("ci", "no checks"));
        return lines;
    }
    let mut summary = vec![];
    for (st, label) in [
        (CheckState::Failure, "failing"),
        (CheckState::Pending, "running"),
        (CheckState::Success, "passed"),
        (CheckState::Neutral, "skipped"),
    ] {
        let n = c.count(st);
        if n > 0 {
            summary.push(format!("{n} {label}"));
        }
    }
    let source = if c.from_pr { "PR checks" } else { "latest runs on branch" };
    let mut head_note = String::new();
    if let Some(sha) = &c.sha {
        head_note = format!(" @{}", short_sha(sha));
        if head.as_deref().is_some_and(|h| h != sha) {
            head_note += " (not HEAD)";
        }
    }
    let age = ago(std::time::SystemTime::now() - c.fetched.elapsed());
    lines.push(kv("ci", format!("{} · {source}{head_note} · {age} ago", summary.join(", "))));
    let mut checks: Vec<_> = c.checks.iter().collect();
    checks.sort_by(|a, b| b.state.cmp(&a.state));
    for ch in checks {
        let (sym, style) = check_style(ch.state);
        let mut v = vec![Span::raw(" ".repeat(11)), Span::styled(format!("{sym} "), style), Span::raw(ch.name.clone())];
        if let Some(e) = &ch.event {
            v.push(Span::raw(format!(" ({e})")).dark_gray());
        }
        lines.push(Line::from(v));
        if let Some(u) = ch.url.as_ref().filter(|_| links) {
            lines.push(Line::from(vec![Span::raw(" ".repeat(13)), Span::raw(u.clone()).underlined()]));
        }
    }
    lines
}

fn draw_footer(f: &mut Frame, app: &App, area: Rect) {
    let line = match (&app.message, &app.mode) {
        (_, Mode::Search { query }) => Line::from(vec![
            Span::raw("/").cyan(),
            Span::raw(query.clone()),
            Span::raw("▏").dark_gray(),
            Span::raw("  ↑↓ move  ⏎ jump/resume  esc done").dark_gray(),
        ]),
        (Some(m), _) => Line::from(m.clone()).yellow(),
        (None, _) => Line::from(format!(
            "j/k move  h/l fold  ⏎ jump/resume  / find  n new  x end  X clean up  g group  e {} ended  u {} links  r refresh  q quit",
            if app.settings.show_ended { "hide" } else { "show" },
            if app.show_links { "hide" } else { "show" }
        ))
        .dark_gray(),
    };
    f.render_widget(Paragraph::new(line), area);
}
