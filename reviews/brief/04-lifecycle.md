# Slice 4 — Worker lifecycle: spawn, restart, kill, restore, cascade

Project: `/home/user/multiplexeur` (Rust, zero third-party crates, binary `mx`).
You are a code REVIEWER. Read-only: do not edit `src/`, `tests/`, `README.md`. Your only write is your report file. You MAY run `mx` commands against a throwaway root: `mx --root /tmp/mxrev4 --socket mxreview4 ...` (create it with `mx --root /tmp/mxrev4 init`), and kill that socket when done. Never touch `/home/user/multiplexeur/.multiplexeur` records or the `mx-review`/`default` sockets.

## Mission
Verify the worker state machine is correct across spawn→running→restart→kill→restore, including parent/child cascades, depth/ordering, and post-reboot recovery. A wrong transition leaves orphaned tmux sessions or records pointing at nothing.

## Read first
- `src/worker.rs:1-470` — whole file: `SpawnRequest`, `generate_name`, `depth_of`, `session_name`, `session_slug`, `spawn`, `restart`, `respawn_record`, `Restored`, `restore`, `kill`, `descendants`, `set_status`, `orchestrator_session`, `orchestrator_session_for_tui`, `is_agent_session`, `unmanaged_session`
- `src/main.rs:336-358` — `cmd_restore`
- `src/main.rs:639-700` — `cmd_status`, `cmd_back`, `cmd_restart`, `cmd_kill`
- `src/registry.rs:258-306` — `tree_order` (how parents-before-children is enforced)
- `tests/integration.rs:190-300`, `:342-432` — restart, kill/forget, cascade delete, restore, long-name collision tests

## Questions to answer with evidence (file:line)
1. `restore`: is ordering by `depth` computed from live records or from a stale stored field? What happens when a parent record is `done` but a child is not — can a child be restored with no parent, and does the tree then render it as a root?
2. `kill` vs `kill --forget` on a parent: what happens to children in each case? Can `--forget` leave live sessions with no record (invisible, unreachable)? Check `descendants` + `registry::remove` + how `mx worker list` treats unmanaged sessions.
3. `restart`: does it preserve `created`, `parent`, explicit status, and task? Does it reuse the same session name and slug? What if the old session did not die (remain-on-exit shell still alive)?
4. `spawn` idempotency: what does it do when the name exists but its session is gone, or when the tmux session exists but the record does not (the `is_agent_session` path)? Is the outcome documented?
5. `session_slug`: `truncate_slug` + fnv hash suffix — what is the actual collision probability for names sharing a long prefix? Construct a colliding pair if possible (the test only covers two names).
6. `set_status`: which statuses are legal, is `done` terminal, and can a worker resurrect itself from `done` (e.g. MCP `set_status running`)? Does status inference from `MX_AGENT` work when the record name differs from the env value?
7. Cycle/self-parent: can a record end up as its own ancestor (spawn from a worker whose parent is itself)? What do `depth_of`, `descendants`, and `tree_order` do then — error, infinite loop, or silent truncation?
8. Every repo claim in README "Sessions, closing mx, and reboots" (table of what survives what) — confirm each row against code.

## Definition of a real finding
A reachable sequence of commands that orphans a live session, deletes a record that still has a live process, loses a restorable worker, corrupts the tree, or loops forever. Include the exact command sequence.

## Output
Write `reviews/04-lifecycle.md`, max 110 lines:

```
# Review — worker lifecycle
## Verdict
## State machine
(mermaid or table: states × transitions × guards, only where it adds information)
## Findings (ranked by severity)
### [S4] Title
- file:line · evidence (command sequence) · impact · fix
## README claims vs code
| claim | code | holds? |
## Questions answered
```

End with `mx worker status done` from your shell. Do not modify any other file.
