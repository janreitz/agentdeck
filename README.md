# agentdeck

A terminal dashboard for [Claude Code](https://claude.com/claude-code) sessions, made to live in a tmux popup.
It shows every running and recent session, what it is doing, how much of your plan limits it used, and the
state of its git checkout. It also launches new sessions into their own git worktrees.

```
 5h ███░░░░░░░ 26% (≈33% now) resets 23:40   week ██░░░░░░░░ 19% (≈20% now) resets Wed 06:00   snapshot 23m old
┌ sessions · by repo ───────────────────────────────      git   5h  week ┐┌ details ──────────────────────────┐
│▾ DraftCAD (8) ●                                               49%   11% ││parallel-kinematics                │
│  ● parallel-kinematics 4m                                ±4 ∅ 4.6%  0.7% ││● your turn                        │
│  ○ Cabo card box in DraftCAD 6m                             ✓ 7.3%  1.0% ││                                   │
│▾ projects (1) ◐                                               16%  2.3% ││recap · 5m ago                     │
│  ◐ Claude Code agent orchestration dashboard 5s               16%  2.3% ││You're adding …                    │
```

Linux only for now (reads `/proc`), and it expects to run inside tmux.

## Install

```sh
cargo install --path .
```

Add a popup binding to `~/.tmux.conf`. `--popup` closes agentdeck after jumping to a session:

```tmux
bind a display-popup -E -w 90% -h 85% "~/.cargo/bin/agentdeck --popup"
```

## Keys

| key | action |
| --- | --- |
| `j` `k` / arrows | move |
| `h` `l` | collapse / expand group |
| `⏎` | jump to the session's tmux pane; on an ended session, resume it (`claude --resume`) and jump there |
| `/` | find: fuzzy-filter the tree by title, repo or branch. Ended sessions are searched only while they're shown (`e`); collapsed groups open up for the search. `⏎` jumps to the match, `esc` leaves the cursor on it |
| `n` | new session in a fresh worktree |
| `x` | end the session: stop claude, close its agentdeck window (asks first) |
| `X` | clean up: end it and remove its worktree (asks first) |
| `g` | group by repo / by status |
| `e` | show / hide ended sessions (last 48h) |
| `u` | show / hide links: the PR, or the worst run, under each row and under every check in the details. They are plain text, so the terminal makes them clickable, also over ssh |
| `r` | refresh now (it also refreshes every second; CI every 20s–2m) |
| `q` `esc` | quit |

## What it shows

**Status** comes from `~/.claude/sessions/<pid>.json`, which every running Claude Code process writes, plus
the session transcript:

| | |
|---|---|
| `!` needs approval | live, not busy, a tool call has no result yet (most likely a permission prompt) |
| `●` your turn | live and idle |
| `◐` working | live and busy |
| `○` ended | the process is gone |
| `?` not started | launched by agentdeck but claude never registered (often the folder-trust prompt) |

"Needs approval" is a heuristic: the transcript can't tell a long-running tool from a pending permission prompt.

**git** shows the session's checkout. Ahead and behind are counted against the last fetch; agentdeck never fetches.

| | |
|---|---|
| `±3` | changed + untracked files |
| `↑2` `↓1` | commits ahead of / behind the upstream |
| `∅` | branch has no upstream (never pushed) |
| `✓` | clean and in sync |

**ci** shows GitHub CI for the branch the checkout is on, fetched with the `gh` CLI (it must be installed
and logged in). It only looks at branches that have an upstream.

| | |
|---|---|
| `#12✓` | the branch has an open PR: its number and the worst state of its checks (all of them, not only Actions) |
| `✗` | no open PR: the newest run of each workflow on the branch's newest commit that has runs. This covers pushes and manually dispatched workflows |
| `✗` `◌` `✓` `–` | something failed / still running / all passed / only skipped or cancelled |

The details pane lists every check, says whether the checks belong to the local HEAD, and shows the PR link.
CI uses the GitHub API, so it's polled less often: every 20s while something is running, otherwise every 2
minutes. `r` re-checks right away.

**5h / week** are each session's share of your plan's usage limits, in percentage points. The header bars
are the last snapshot Claude Code saved from `/usage` (in `~/.claude.json`). It only updates now and then,
so the grey `(≈N% now)` extrapolates it:

1. API-list-price-equivalent spend from the window start until the snapshot, divided by the snapshot's
   percentage, gives a rate in dollars per point.
2. Spend since the snapshot, divided by that rate, is added on top. Each session's column is its own spend
   in the window divided by the same rate.

Treat these as estimates: API price is only a stand-in for how plan usage is counted, and the 5h number
includes claude.ai chats in the calibration. Running `/usage` in any session refreshes the snapshot.

**Recap** is the short summary Claude Code writes when you return to a session after being away
(`system`/`away_summary` in the transcript). Not every session has one.

## Launching sessions

`n` opens a repo picker: repos you have sessions in plus git repos directly under `~/projects`. Then it asks
for a name, a base, a model and an optional first prompt. The model is a selector (←/→): `default` passes no
`--model`, so claude uses your configured default. The others come from `models` in `ui.json`: aliases like
`opus` or full model names. The form starts on the model you picked last. agentdeck then:

1. Creates the branch `<name>` and a worktree at `<repo>/.claude/worktrees/<name>` (the layout `claude --worktree`
   uses). If the repo doesn't ignore `.claude/worktrees/`, it adds it to the repo's local `.git/info/exclude`.
2. Opens a background tmux window there running `claude --session-id <uuid> -n <name> [--model <model>] [prompt]`. When claude
   exits, the window drops into a shell in the worktree.

## Ending and cleaning up

`x` stops claude (SIGTERM, then SIGKILL after 3s) and, for sessions agentdeck launched, closes their tmux
window. The transcript stays, so `claude --resume <id>` still works.

`X` does the same, then removes the session's worktree: the one agentdeck created, or any linked worktree
the session runs in (e.g. from `claude --worktree`). Main checkouts are never removed. Before it does anything
it lists what it will do and warns about uncommitted files (they are lost), unpushed commits and branches
that were never pushed. The branch is deleted with `git branch -d`, so git keeps it if it isn't merged.
`X` refuses while another live session works in the same worktree.

## Resuming

`⏎` on an ended session runs `claude --resume <id>` in the directory it ran in, keeping the session id, so
the row turns live again. If agentdeck launched the session and its window is still sitting at a shell, the
resume runs there. Otherwise a new tmux window opens. A session whose worktree was removed can't be resumed
from the dashboard.

## Files

| path | contents |
|---|---|
| `~/.local/state/agentdeck/ui.json` | grouping, ended filter, collapsed groups, `repo_dirs` (where to look for repos), `models` and the last `launch_model` |
| `~/.local/state/agentdeck/workspaces.json` | sessions launched by agentdeck: worktree, branch, base, tmux pane |

agentdeck only reads Claude Code's files: `~/.claude/sessions`, `~/.claude/projects/**/*.jsonl` and
`~/.claude.json`. Their formats are internal to Claude Code and may change between versions. The parser
ignores records and fields it doesn't know.
