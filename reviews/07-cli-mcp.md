# Review — CLI & MCP

## Verdict

Not safe for machine consumers yet. `tools/list` emits 11 lines of invalid JSON
(S7-1), `worker spawn` retargets on any `--root`/`--socket` token in its tail
(S7-2), and `install codex` can write a key into a foreign TOML table (S7-3).
Dead-pane capture (S7-4) and status refresh (S7-5) differ between CLI and MCP.

## Findings (ranked by severity)

### [S7-1] `tools/list` is 11 lines, so no MCP client can parse it
- src/mcp.rs:336-346 returns pretty-printed text; mcp.rs:36-48 appends one newline
  per response and joins nothing.
- Repro: `printf '%s\n' '{"jsonrpc":"2.0","id":2,"method":"tools/list"}' | ./target/debug/mx mcp`
- Observed: 11 lines, 9 unparseable (`{"jsonrpc":...,"result":{"tools":[`, one tool
  per line, then `]}}`). Discovery fails for every harness; mcp.rs:353-357 parses
  `tools_json()` so the test passes. Fix: compact output, assert one line.
### [S7-2] The "safe command" tail scan eats a real `--root`/`--socket`
- src/main.rs:86-124 re-scans the tail when the command is listed at 91-102;
  `spawn` (95) and `worker spawn|new|start` (100) are there.
- Repro: `mx --root /tmp/sp12 worker spawn --name r --task fix --root /tmp`
- Observed: exit 0, record in /tmp/.multiplexeur/workers, none in /tmp/sp12, task
  stored as "fix". `--task fix --socket evil` runs tmux on `evil`; `mx --root
  /tmp/sp13 -- spawn ... --root /tmp` also retargets. A quoted task survives.
- Expected: options apply only pre-command (main.rs:260-262). `back` is unlisted,
  so `mx back --socket zz` uses it as the session name (635-641) while
  `doctor --socket zz` honours it. Fix: drop the tail scan.
### [S7-3] `install codex` can nest `developer_instructions` under another table
- src/mcpconfig.rs:211-215 appends at EOF, but 186-208 owns only the
  `[mcp_servers.mx]` slice, so a later `[history]` captures the key.
- Repro: config with `[history]` after a stale `[mcp_servers.mx]`, then
  `CODEX_HOME=/tmp/mxrev7cfg mx --root /tmp/mxrev7b install codex`.
- Observed (tomllib): `history.developer_instructions` holds the note; no top-level
  key. `toml_string` (154-156) escapes only backslash and quote, so a root with a
  newline writes `args = ["mcp", "--root", "/tmp/mxrev7\nline"]` -> Illegal
  character. Fix: insert above the first table, escape controls, parse in a test.
### [S7-4] `mx worker capture` refuses the pane whose crash output it should show
- src/main.rs:605-607 gates on `session_live` (tmux.rs:82-92), false when
  `#{pane_dead}` is 1; src/mcp.rs:190 gates on `has_session` (tmux.rs:52-57).
- Repro (fake tmux, `pane_dead=1`, capture prints SLOWDIE-OUTPUT):
  `mx --root /tmp/dead worker capture kid`, also with `--json`.
- Observed: "worker kid is not running", exit 1; MCP `read_worker` returns the
  output with `isError:false`. `remain-on-exit` keeps that crash log. Fix: gate on
  `has_session`.
### [S7-5] MCP `read_worker` says running forever; only `list_workers` reconciles
- src/mcp.rs:187-199 prints `a.status_label()` from `find` unrefreshed; `list_workers`
  refreshes (147-160), like CLI `list` (main.rs:450) and `status` (793-821).
- Repro (dead-pane fixture, record running): `read_worker` -> "Status: running",
  `list_workers` -> "status":"exited". AGENTS.md:11 tells agents to follow work
  with `read_worker`, so crashed workers look healthy. Fix: share one reconcile.
### [S7-6] `cmd_list` prints untrusted name/task raw; four more sites share it
- src/main.rs:476-486 prints `a.name`, `a.harness`, `shorten_path(task, 70)`;
  `shorten_path` (util.rs:378-398) only clips.
- Repro: record `{"name":"esc","task":"line1\u0000line2 \u001b[31mred",...}` then
  `mx --root /tmp/js --socket jsprobe worker list | cat -v` -> "line1^@line2
  ^[[31mred"; a `\u001b[2J` name prints as "bad^[[2Jname".
- Same gap at main.rs:654 (status), 438-439 (config), 723-726 (doctor), 692-694
  (kill). `sanitize_terminal_text` is already used at 609, tui.rs:321-324 and
  mcp.rs:191. Names are validated only at spawn (worker.rs:78-88), never on read
  (registry.rs:184-214).
### [S7-7] `write_instructions` duplicates the block when one marker survives
- src/mcpconfig.rs:53-58 needs both markers; a lone `mx:begin` hits the append
  branch (61-63). Repro: `printf '# rules\n\n<!-- mx:begin -->\nold stale\n' > AGENTS.md; mx install omp`
- Observed: two `mx:begin` blocks after run 1, one after run 2; reversed markers
  yield two blocks plus the stale text. The test (288-301) starts clean and counts
  one marker, so it cannot see this. Fix: replace from a lone begin marker to EOF.
### [S7-8] OMP `message_children` never finds a child; `message_parent` sends to ""
- tools/mx-omp.ts:197-207 parses `list --json` as `{workers:[...]}`; the CLI emits
  a bare array (main.rs:451-469): node on a list with `parent:"rev7"` yields
  "parsed type: array", "kids: []" -> "no children". tools/mx-omp.ts:173 sends to
  `process.env.MX_PARENT || ""` -> unknown agent, where MCP (mcp.rs:215-217) says
  "this worker has no parent".
### [S7-9] JSON numbers are u64-only, so numeric ids/params can fail
- src/registry.rs:421-430 accepts digits and a minus sign, then parses `u64`, so
  `{"jsonrpc":"2.0","id":1.5,"method":"ping"}` returns `{"id":null,
  "error":{"code":-32700,"message":"parse error"}}`; same for a param `-1`.
  `id:true`/`id:{}` echo as `id:null` (mcp.rs:320-326); missing `id` (67-70) is a notification.

## Surface parity matrix

| tool | mcp.rs | mx-omp.ts | AGENTS.md | matches? |
|---|---|---|---|---|
| spawn_worker | 106 | 53 | yes | names/arity yes; MCP also rejects empty task |
| list_workers | 143 | 100 | yes | MCP envelope vs OMP bare array |
| read_worker | 187 | 120 | yes | dead-pane capture; only MCP list refreshes |
| message_worker | 200 | 140 | yes | yes |
| message_parent | 213 | 163 | yes | no: OMP sends to "" without MX_PARENT |
| message_children | 227 | 185 | yes | no: OMP parses the wrong shape |
| set_worker_status | 260 | 222 | yes | MCP allows "killed", OMP enum does not |
| back_to_orchestrator | 266 | absent | absent | README:189 lists it; neither OMP nor AGENTS.md does |

## Probe transcript

`initialize` ok (2024-11-05); `tools/list` 11 lines (S7-1); unknown method -32601;
bad JSON -32700; no `id` silent; batch array -32600; EOF without final newline
handled; 4 MB line handled, no cap; invalid UTF-8 exits 1. `tools/call` failure
returns `content[0].text` + `isError:true` (mcp.rs:89-93), correct. `install codex`
twice is identical; `CODEX_HOME` honoured; a root with a space parses, a newline
breaks the TOML (S7-3). `restore` with a missing harness -> 1; `doctor` bad config
-> 1; `install` no arg -> 1; `orchestrator-prompt` -> 0. `capture --json` escapes
via `json_string`; `--lines` before NAME is read as the agent name; `--lines 0` ->
max(1); trimming only without `--json`.

## Questions answered

1. main.rs:91-122 strips `--root`/`--socket` pairs from the tail; two failures in
   S7-2. `--socket` is consistent there, not for `back`.
2. All commands exist; `spawn --help` errors, `worker --help` works; README:208
   contradicts `install codex` writing `CODEX_HOME/config.toml` (README:184).
3. See S7-1/S7-9 and the transcript; init, ping, notifications and EOF are fine.
4. Correct: mcp.rs:89-93 returns `isError` inside a successful result.
5. Names and arity match for seven tools; `back_to_orchestrator` is missing from
   OMP and AGENTS.md; three differ in behaviour (matrix).
6. Idempotent; `CODEX_HOME` honoured (177-180); `toml_string` breaks on controls
   (S7-3); instructions duplicate only with a lone marker (S7-7).
7. No timeout (mx-omp.ts:24-36); abort kills the child (exit 143 at 151 ms on a
   5 s sleep); sentinel falls back to `mx`; output trimmed, never truncated.
8. Escaped correctly and parses; `--lines` works after NAME; JSON keeps leading
   blanks, text mode trims both edges.
