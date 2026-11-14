# worker-lifecycle

## Purpose
`src/worker.rs` owns the whole life of an mx worker: it turns a `SpawnRequest`
into a registered record plus a tmux session (name validation, brief injection,
harness command build, env, sandbox wrap), and it implements the read/refresh,
restart, restore, wait, kill and set-status operations shared by the CLI, the
TUI and the MCP server. It is the single writer of status transitions that all
three surfaces consume, so the same record does not read differently per
surface (src/worker.rs:640).

## Key files
- src/worker.rs — spawn/restart/restore/kill/wait/refresh/status orchestration.
- src/registry.rs — `Worker` record, JSON store, `workers.lock` flock, `Worker` serialization.
- src/tmux.rs — every tmux interaction (new-session, respawn-pane, env, capture, panes).
- src/config.rs — `Harness`/`Config`, `{placeholder}` expansion, `brief()` text.
- src/mcpconfig.rs — per-worker MCP wiring (`setup_in`), `harness_kind`, `TOOL_NAMES`.
- src/policy.rs — `ToolPolicy` (`all`/`parent-only`/list, subset rule).
- src/sandbox.rs — `wrap()`/`wrap_command()` bwrap command construction.
- src/main.rs — CLI dispatch (`mx worker ...` at src/main.rs:519), TUI actions (src/main.rs:1715).
- src/mcp.rs — native MCP tools that call worker.rs (src/mcp.rs:196).
- tests/integration.rs — fake-tmux end-to-end coverage of this layer.

## Structure & entry points
- `SpawnRequest` src/worker.rs:8, `Spawned` src/worker.rs:36.
- `spawn` src/worker.rs:83 — full sequence described below.
- `session_slug` src/worker.rs:73, `session_name` src/worker.rs:67, `generate_name` src/worker.rs:41.
- `depth_of` src/worker.rs:47, `descendants` src/worker.rs:948 — parent-link walks with cycle guards.
- `refresh_statuses` src/worker.rs:640 — tmux snapshot + Prime roster; `prime_snapshot` src/worker.rs:726.
- `discover_prime_identity` src/worker.rs:456, `adopt_prime_identities` src/worker.rs:523, `claimed_prime_ids` src/worker.rs:506.
- `restart`/`restart_with` src/worker.rs:569/581, `respawn_record` src/worker.rs:741, `restore` src/worker.rs:834.
- `kill` src/worker.rs:855, `wait` src/worker.rs:974, `set_status` src/worker.rs:1129, `send` src/worker.rs:1153 (dead code).
- `orchestrator_session` src/worker.rs:1170, `orchestrator_session_for_tui` src/worker.rs:1190, `omp_session_dir` src/worker.rs:616.

## Behavior & data flow
spawn (src/worker.rs:83-451), in order: trim+validate the name (empty, <=48
chars, charset `alnum + space _ - . : / @`, src/worker.rs:89-104); derive the
session as `general.session_prefix + session_slug(name, 36)` and require
ASCII `[A-Za-z0-9_-]`; take `registry::lock` and reject a duplicate name, a
session already used by another record, or an untracked live tmux session of
the same name (src/worker.rs:118-136); canonicalise the dir; resolve the
harness; classify harness kind for OMP/Prime; compute parent (explicit
`request.parent` wins, `Some("")` is a real root, absent falls back to
`MX_AGENT` then `MX_WORKER`, src/worker.rs:191-207) and depth (`depth_of(parent)+1`,
0 for a root), enforcing `general.max_depth` (default 4). The mx tool policy is
computed next: inherited from the parent record (orchestrator/root => all),
`request.mx_tools` parsed and required to be a subset of it (src/worker.rs:231-244).
Then, in order: build the brief (`config::brief`, plus `brief_extra`) unless
`general.brief=false`; `mcpconfig::setup_in` writes this worker's MCP files and
returns extra argv; OMP gets `--session-dir .multiplexeur/omp/sessions/<session>`
(plus `--continue` when resuming); codex kind gets `write_codex_profile`;
`harness.build_command`/`build_resume_command` renders the shell command with
`expand`; the sandbox is resolved (fail before tmux) and `wrap_command`
prefixes `binary args -- /bin/sh -c '<command>'`; finally `tmux.new_session`
creates the session and env, then the record is saved (kill-session rollback on
save failure, src/worker.rs:433-435). Status is `waiting` when the task is
empty, else `running` (src/worker.rs:406). Prime workers additionally poll the
daemon up to 10s via `discover_prime_identity` and re-save with
file+id, or attach a warning.

Env injected into the session (src/worker.rs:357-379): MX_AGENT, MX_WORKER,
MX_AGENT_SESSION, MX_ORCHESTRATOR, MX_PROJECT, MX_PARENT, MX_DEPTH, MX_BRIEF,
MX_BIN (current_exe), MX_TMUX_SOCKET and MX_TOOLS (`all` or a comma list).

refresh_statuses is the only place statuses change implicitly: one `list-panes`
snapshot (a session counts as live only if it has at least one non-dead pane);
Prime workers consult one daemon snapshot per distinct harness name (aliases
may point at different daemons) and adopt missing identities without ever
overwriting one; a vanished session sets `exited` unless the status is
`killed|done|error|paused`; a live session only revives `exited` to `waiting`
(src/worker.rs:699-717). The revival is in-memory only — `mx worker list` does
not re-save the record.

restart_with takes the lock, optionally overrides sandbox (`none` clears) and
tool policy on the record, kills a live session, then `respawn_record`, which
revalidates dir/harness, removes the record and calls spawn (reentrant lock),
preserving created/orchestrator/parent/sandbox/tools; OMP and Prime resume
(`--continue`/`--resume` + prime identity) unless `--fresh`, and a resume sends
no prompt but restores the record's task afterwards (src/worker.rs:809-819). On
spawn error the old record is re-saved. restore recreates every record whose
session is gone, parents first (`sort_by_key(depth)`), skipping `killed`/`done`.

kill takes the lock, computes the descendant subtree (deepest first), stops
Prime sessions for workers that have an identity (one fresh roster per harness,
refuses to proceed when the roster is not ready), kills each tmux session, and
either removes the record (`--forget`) or writes `killed`. `kill --forget` on
an unknown name also attempts `remove` (corrupt-file cleanup, src/worker.rs:863).
wait polls the registry every 400ms: pending = selected, not
done/killed/error, pane alive (Prime workers follow their daemon row instead);
a worker whose captured 40-line hash (or Prime activity tuple) is unchanged for
>=6s is reported `(idle)`/settled; timeout is clamped to 1..=120s; the report is
one line `finished: ... pending: ... statuses: name[(idle)]=<status>`.

## CLI / API surface
- `mx worker spawn --name N [--harness H] [--task T] [-d DIR] [--sandbox P|none]
  [--mx-tools all|parent-only|LIST] [--open]`; name max 48 chars (src/main.rs:1048).
- `mx worker list [--json]` (json = `registry::to_json_line` array), `capture NAME [--lines N|--json]`,
  `status NAME STATE` (or `status STATE` inside a worker, via MX_AGENT then MX_WORKER),
  `wait [NAME...] [--timeout SEC]` (default 45), `restart NAME [--fresh] [--sandbox ...] [--mx-tools ...]`,
  `kill NAME [--forget]`, `send NAME TEXT`, `open NAME`; aliases list/ls, spawn/new/start,
  open/attach/go, send/message, capture/tail/read, kill/rm/delete (src/main.rs:528-543).
- Unimplemented and reported as such: `mx worker inbox`, `log/logs`, `purge` (src/main.rs:339).
- Global: `--root DIR`, `--socket NAME` (before the command), env `MX_TMUX_SOCKET`,
  `MX_PROJECT` (root override); socket order: --socket, general.socket, MX_TMUX_SOCKET,
  per-project `mx-NAME-hash` (src/main.rs:616-643).
- MCP tools (src/mcp.rs:488): spawn_worker, wait_workers, list_workers, read_worker,
  message_worker, message_parent, message_children, set_worker_status; `list_workers`
  returns `{"calling_agent","parent","workers":[...]}`; `wait_workers`
  `timeout_seconds` max 120; tool calls outside the worker's policy are refused at call
  time (src/mcp.rs:189).
- Record JSON keys: name, harness, task, dir, session, created, updated, status,
  orchestrator, parent, depth, socket, prime_session_file, prime_session_id, sandbox,
  mx_tools (null = unrestricted); file name `<slug>-<16-hex-fnv1a>.json` (src/registry.rs:269).

## Invariants & gotchas
- Session slug = first 36 chars of the slugified name; only when truncation
  happened, `-<4 hex>` from bits 16..32 of the 64-bit FNV-1a hash is appended
  (src/worker.rs:73-81). Two long names sharing the first 36 slug chars and 16
  hash bits produce the same session; the second spawn is rejected with
  "session ... is already used by ..." (verified live).
- All registry mutations go through the reentrant flock (`workers.lock`,
  src/registry.rs:84-135); spawn's check-then-create is serialised by it.
- `registry::list` deduplicates by name across `.multiplexeur/workers` and the
  legacy `agents/` dir, preferring the canonical filename then newest `updated`,
  and returns tree order (src/registry.rs:160-215).
- Statuses that never auto-change: killed, done, error, paused — a vanished pane
  does not demote them; `exited` otherwise, and `exited -> waiting` when a live
  pane reappears, but the revival is not persisted by `list`.
- Spawn rejects a live tmux session with the derived name that has no record,
  so orphan sessions must be closed or renamed.
- Parent self-reference is dropped to "" (src/worker.rs:203); depth walks keep a
  visited set so hand-edited two-node cycles cannot spin (src/worker.rs:53).
- A child policy can only narrow: `is_subset_of` against the parent's record
  (or `ToolPolicy::all` for a root), errors mention "widens" (src/worker.rs:231).
- `wait` calls `Config::load` even when no Prime worker exists (src/worker.rs:985),
  so a broken config fails wait; `list` deliberately avoids that for non-Prime projects.
- tmux targets always use `=name` / `=name:` (exact match), new sessions are
  created idle then `remain-on-exit on`, env set, then `respawn-pane -k`; a
  harness that dies within ~120ms fails the spawn and the session is killed
  (src/tmux.rs:96-181).
- kill is subtree-wide and deepest-first; `--forget` removes records, plain kill
  keeps them as `killed` (so a later spawn of the same name is refused until forgotten).
- restart preserves created/orchestrator/parent/tools/sandbox; a resumed OMP/Prime
  worker gets no prompt but keeps its original task in the record.
- Codex spawns write `~/.codex/mx-<name>.config.toml`; a read-only home fails the
  spawn (verified: "cannot write ... Read-only file system").
- `worker::send` is dead code: the CLI `send` re-implements the locked sequence in
  src/main.rs:1136 and uses `session_live` (a dead pane refuses).

## Tests & verification
- src/worker.rs has no unit tests; coverage lives in tests/integration.rs with a
  fake `tmux` shim prepended to PATH (tests/integration.rs:31) — spawn/capture/kill
  (576), duplicate+validation (627), restart (644), OMP resume (658), parent tree
  (707, 842), status env inference (748), kill/forget (774), subtree delete (805),
  restore rooting (878), long-name collisions (1097), explicit status survival (1115),
  sandbox/tool policy (360-489), Prime lifecycle (1159-1520). `cargo test --offline`
  passes 96 unit + 41 integration tests; it must run with mx's own env cleared
  (with MX_AGENT/MX_TOOLS set the two mcp unit tests hide/refuse tools; with
  MX_PROJECT set the two install tests write to the real project and fail).
- Manual: `mx worker spawn/list/capture/status/wait/restart/kill` in a scratch
  project; `printf '{"jsonrpc":...}' | mx mcp` exercises the MCP layer.
- Live tmux verification is impossible in this sandbox (tmux connect returns
  EPERM); the fake-tmux command log (`new-session`, `respawn-pane`,
  `set-environment`, `kill-session`) is the reliable substitute.

## Facts worth putting in AGENTS.md
- Worker records live in `<root>/.multiplexeur/workers/<slug>-<16hex>.json`; the
  filename is derived from the name and all writes are flock'd via
  `.multiplexeur/workers.lock` (src/registry.rs:230-238, 269).
- A worker's tmux session is `<session_prefix><truncated slug>`; names longer
  than 36 slug chars gain a 4-hex hash suffix, and genuine collisions are
  rejected with "session ... is already used by ..." (src/worker.rs:73-81, 122-130).
- Status vocabulary is exactly running, waiting, done, error, paused, killed;
  refresh adds `exited` for vanished/dead sessions and never demotes
  killed/done/error/paused (src/worker.rs:1129, 699-717).
- `mx worker kill NAME` closes the worker's whole subtree, deepest first, and
  keeps records as `killed`; only `--forget` deletes them (src/worker.rs:855-945).
- restart/restore rebuild a worker from its record, preserving created,
  orchestrator, parent, sandbox and mx_tools; OMP and Prime resume their
  conversation unless `--fresh` (src/worker.rs:741-825).
- A worker inherits its parent's mx tool policy and may only narrow it; the
  orchestrator is unrestricted (src/worker.rs:223-244).
- Nesting is capped by `general.max_depth` (default 4), and a spawn whose name
  equals its inferred parent records an empty parent instead (src/worker.rs:203-220).
- `wait` treats stable output for >=6s as finished, clamps its timeout to
  120s, and reports `finished/pending/statuses` on one line (src/worker.rs:974-1127).
- Every spawned session receives MX_AGENT, MX_WORKER, MX_AGENT_SESSION,
  MX_PROJECT, MX_PARENT, MX_DEPTH, MX_TMUX_SOCKET and MX_TOOLS in its
  environment (src/worker.rs:357-379).
