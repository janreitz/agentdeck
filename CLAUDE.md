# agentdeck

## Handing a feature over for testing

Work usually happens in a worktree under `.claude/worktrees/<name>`. When a feature is ready for the user to
try, install it from that worktree:

```sh
cargo test && cargo install --path .
```

The tmux popup (`prefix a`, bound in `~/.tmux.conf`) runs `~/.cargo/bin/agentdeck --popup` and starts a fresh
process each time, so the next popup picks up the new build. No tmux reload is needed. Only if the binding
itself was changed, run `tmux source-file ~/.tmux.conf`. An agentdeck that's already open outside the popup
needs a restart.

Never test `x` / `X` (end / clean up) on the session you're running in: it stops you and deletes the
worktree with the uncommitted work. Launch a throwaway session with `n` instead.
