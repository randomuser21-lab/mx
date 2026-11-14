# tmux-layer

## Purpose
src/tmux.rs is the single place where mx talks to tmux. It wraps one tmux server
selected by `-L <socket>`, creates worker sessions that survive harness exit
(remain-on-exit), and exposes the primitives every other layer uses: session and
pane liveness, capture, send-keys, kill and attach/switch. Socket choice,
session naming and status policy live outside this file (main.rs / worker.rs).

## Key files
- src/tmux.rs — `Tmux` (395 lines); all tmux argv construction and the `inside_tmux()` check.
- src/main.rs — socket_for/project_socket (616-643), session_live gates in send/capture/open/back (1143/1168/1239/1507), TUI attach/switch (1517-1524, 1725-1751), doctor tmux check (1356-1368).
- src/worker.rs — spawn calls new_session (380), status refresh from panes() (649), wait snapshot+hash (1020, 1077), kill/restore/restart gates (608, 839, 932).
- src/mcp.rs — read_worker captures 80 lines (292); message tools gate on has_session/session_live (313, 329, 352).
- src/sandbox.rs — socket_dir() (156-165) makes the tmux socket directory writable inside bwrap.
- tests/integration.rs — fake `tmux` sh shim on PATH (30-59); 41 integration tests assert on logged argv.

## Structure & entry points
- `Tmux { socket }` tmux.rs:4-7; `Tmux::new` trims the socket (20-24). Empty socket = tmux default
  server; otherwise every command gets `-L socket` (base 26-32). `run` (34-46) spawns
  `tmux <args>` with stdin null and returns "cannot run tmux: e" on spawn failure.
- `available()` 48-52 = `tmux -V` exits 0.
- `has_session(name)` 54-59 = `has-session -t =name`; any failure (including an unreachable
  socket) reads as false.
- `session_state(name)` 64-79 — same command but Err on transport failure; Ok(false) only when
  stderr (lowercased) contains "can't find session"/"session not found"/"no server running".
- `session_live(name)` 84-94 = `list-panes -t =name: -F '#{pane_dead}'` true iff some line is 0.
- `new_session(name, dir, command, envs)` 96-181 — create idle, configure, respawn (see below).
- `append_status_hint` 183-189 = `set-option -a -t =name: status-right TEXT` (session-scoped append).
- `bind_return_key(key, orchestrator)` 191-210 = `bind-key -T prefix KEY switch-client -t =orchestrator`;
  no-op when either string is empty; the binding is server-global (no per-session scope in tmux).
- `switch_client` 212-225 = `switch-client [-c <client_tty>] -t =session`.
- `attach` 227-243 = `attach-session -t =session` with inherited stdio; non-zero exit with the
  session gone is Ok ("that is a normal way to leave").
- `kill_session` 245-253 = `kill-session -t =name`; success, or session_state==Ok(false), is Ok.
- `send_text` 255-299 — single line: `send-keys -t =name: -l -- TEXT`; multi-line: load-buffer
  `-b mx-<pid> -` with the text on stdin, then `paste-buffer -d -p -b mx-<pid> -t =name:`;
  a final `send-keys -t =name: Enter` always runs.
- `capture(session, lines)` 301-324 — `capture-pane -p -J -t =name: -S -<lines.max(1)>`; falls back
  to `capture-pane -p -J -t =name: -a` when the plain capture is blank or has no alphanumeric.
- `sessions()` 326-341 = `list-sessions -F '#{session_name}'`; `panes()` 343-364 =
  `list-panes -a -F '#{session_name}\t#{pane_dead}'`. Both return an empty Vec on any failure.
- `current_session()` 366-377 = `display-message -p '#S'`; `current_client_tty()` 379-390 =
  `display-message -p '#{client_tty}'`.
- `inside_tmux()` 393-395 — `TMUX` env set and non-empty.

## Behavior & data flow
1. Socket selection main.rs:616-629: `--socket` > cfg.general.socket > MX_TMUX_SOCKET >
   project_socket(root) (633-643) = `mx-<dir slug, 20 chars>-<fnv1a32 of canonical root>`.
   Verified: the socket suffix is the low 32 bits of fnv1a(canonical project root); the worker running this probe matched its own MX_TMUX_SOCKET.
2. Spawn: worker::spawn derives session = session_prefix + slug (worker.rs:67-106) and calls
   new_session (380) with the env vector MX_AGENT…MX_TOOLS (357-379) and the sandbox-wrapped
   command (336-352). Verified argv order from a fake-tmux log: `new-session -d -s NAME -c DIR`;
   `set-option -w -t =NAME: remain-on-exit on` (failure ignored); `set-environment -t =NAME K V`
   per env var (kills the session and errors on failure); `respawn-pane -k -t =NAME: -c DIR CMD`
   (kills and errors on failure). Creating idle first avoids racing remain-on-exit (comment 103-105).
3. Immediate-failure detection 129-172: after respawn it polls `list-panes -t =NAME: -F #{pane_dead}`
   up to 8 times (sleep `10<<min(n,4)` ms; loop exits once 120 ms elapsed). On a dead sample it
   captures 40 lines, runs kill-session and returns "harness exited immediately in `NAME`: …"
   with up to 4 sanitized lines. Verified with a fake tmux always reporting dead: spawn errored
   with the captured text and issued `kill-session`. A final has_session check yields
   "session exited immediately (check the harness command)" when the session vanished anyway.
4. Status/liveness: worker::refresh_statuses (640-760) takes ONE panes() snapshot, maps
   session→all-panes-dead, and derives statuses; `mx doctor` reuses sessions() for the live count
   (main.rs:1446-1452).
5. Read paths: CLI capture (main.rs:1171, default 80 lines), TUI preview at least every 1.5 s
   (main.rs:1641, 60 lines, last 24 shown), MCP read_worker (mcp.rs:292, 80 lines); all run the
   output through util::sanitize_terminal_text (util.rs:135+).
6. Send paths: CLI worker send (main.rs:1143-1146), MCP message_worker/parent/children. Gates
   differ: message_worker uses has_session (mcp.rs:313) so it can press Enter into a dead pane;
   message_parent/children use session_live (329, 352); CLI send uses session_live (1143).
7. Navigation: enter_session (main.rs:1517-1524) uses switch_client when inside_tmux() else attach;
   the TUI resolves the worker's recorded socket first (worker_tmux 1497-1503, empty socket →
   Tmux::new("default"), i.e. the no-`-L` default server) and quits after switch-client.

## CLI / API surface
- No command of its own; every mx command funnels through Tmux. Global `--socket NAME` flag,
  `general.socket` config and `MX_TMUX_SOCKET` env select the -L socket (main.rs:616-629).
  Workers are launched with `MX_TMUX_SOCKET=<socket>` in their environment (worker.rs:375).
- Exact tmux argv emitted: `-V`; `has-session -t =NAME`;
  `list-panes -t =NAME: -F #{pane_dead}`; `list-panes -a -F '#{session_name}\t#{pane_dead}'`;
  `new-session -d -s NAME -c DIR`; `set-option -w -t =NAME: remain-on-exit on`;
  `set-environment -t =NAME K V`; `respawn-pane -k -t =NAME: -c DIR CMD`;
  `kill-session -t =NAME`; `bind-key -T prefix KEY switch-client -t =NAME`;
  `switch-client [-c TTY] -t =NAME`; `attach-session -t =NAME`;
  `send-keys -t =NAME: -l -- TEXT`; `send-keys -t =NAME: Enter`;
  `load-buffer -b mx-<pid> -`; `paste-buffer -d -p -b mx-<pid> -t =NAME:`;
  `capture-pane -p -J -t =NAME: -S -N` (+ `-a` fallback);
  `list-sessions -F #{session_name}`; `display-message -p #S` / `#{client_tty}`.
- Worker JSON (registry.rs:349-393, `to_json_line`): name, harness, task, dir, session, created,
  updated, status, orchestrator, parent, depth, socket, prime_session_file, prime_session_id,
  sandbox, mx_tools. `mx worker list --json` prints an array of these; MCP list_workers wraps them
  as `{"calling_agent":…,"parent":…,"workers":[…]}` (mcp.rs:270-275).
- Capture depth per surface: CLI 80 (`--lines/-n`), MCP 80, wait hash 40 (worker.rs:1078),
  immediate-failure read 40 (tmux.rs:159).

## Invariants & gotchas
- Targets are exact-match: `=name` for sessions, `=name:` for the active pane; prefix ambiguities
  between session names are impossible.
- has_session is true for a dead pane (remain-on-exit), so it means "there is a pane to read";
  session_live means "a harness is still alive" (tmux.rs:54-94; mcp.rs:289-292).
- session_state returns Err, not Ok(false), for an unreachable socket, so kill_session cannot turn
  "cannot connect" into a successful kill (tmux.rs:61-79, 245-253).
- An empty socket always means the default server; `Tmux::new("default")` (worker_tmux) is literally
  a server called default without `-L`, used for records written before per-project servers
  (main.rs:1497-1503).
- send_text always presses Enter, even for empty text: CLI send refuses empty messages
  (main.rs:1139-1141) but MCP message_worker only requires the string to exist, so
  `{"message":""}` just sends Enter. Verified against the fake tmux (log shows only
  `send-keys -t =mx-c: Enter`).
- Multi-line send goes through a shared buffer named `mx-<pid>` and bracketed paste
  (`paste-buffer -d -p`, `-d` frees the buffer; on paste failure the buffer is deleted explicitly).
- capture's `-a` fallback triggers on "no alphanumeric char in the trimmed plain output". Verified:
  fake primary screen printing only a clear-screen escape returned the alternate screen content.
- sessions()/panes() swallow failures into empty vectors, but capture() and run() surface errors;
  with an unreachable socket every worker lists as exited (observed live: "error connecting to
  /tmp/tmux-<uid>/mx-<project>-<hash8> (Operation not permitted)").
- append_status_hint is intentionally session-scoped; the comment warns `-g` would append to the
  server-wide status-right and grow on every spawn (183-189).
- bind_return_key rebinds a prefix key for the whole tmux server (191-210), so each spawn can
  overwrite the "return to orchestrator" key.
- new_session ignores set-option failures but fails hard on set-environment/respawn-pane, killing
  the half-built session before returning the error (113-129).
- A harness that dies after the 120 ms probe window keeps a dead pane; it is reported as exited by
  refresh, not as a spawn error (129-155).
- inside_tmux() reads only `TMUX`; with a scrubbed env mx chooses attach instead of switch-client
  (393-395, main.rs:1518, 1740).
- switch_client targets the tty of whichever client tmux reports; with no client it falls back to
  plain `switch-client -t` (214-219).
- Sandboxed workers need the socket dir writable: sandbox::socket_dir returns
  `$TMPDIR|/tmp` + `tmux-<uid>` (read from /proc/self/status) and it is passed to bwrap as a
  writable bind (sandbox.rs:156-178; worker.rs:335-342).

## Tests & verification
- No unit tests in src/tmux.rs (no `#[cfg(test)]`); coverage comes from tests/integration.rs, whose
  fake `tmux` sh shim (30-59) records argv and reads a session-name state file. Assertions cover
  new-session/set-environment/respawn-pane (584-598), restore re-creating only missing sessions
  (1050-1073), Prime kill ordering vs `kill-session` (1239-1262) and tmux pane fallback (1475+).
- `cargo test --offline` passes: 96 unit + 41 integration tests (verified; a worker shell must
  scrub MX_AGENT/MX_TOOLS/MX_PROJECT etc. or a few tests fail on inherited identity).
- `cargo build --offline` is clean; `./target/debug/mx --help`, `mx worker spawn --help` and
  `mx doctor` were run. Manual fake-tmux probes verified: spawn argv order and env list,
  multi-line send via load-buffer/paste-buffer, blank-primary capture falling back to `-a`,
  immediate-death detection + kill-session, and project-socket derivation matching MX_TMUX_SOCKET.
- The real tmux socket is unreachable from this sandbox ("Operation not permitted" on
  /tmp/tmux-<uid>/*), so live attach/switch-client were verified by reading tmux.rs/main.rs only.

## Facts worth putting in AGENTS.md
- All tmux interaction goes through src/tmux.rs; add a method there instead of shelling out to tmux elsewhere.
- Session and pane targets are exact: `=name` / `=name:` (tmux.rs:54-59, 84-94, 255-303).
- New sessions are created idle, then remain-on-exit, then set-environment, then respawn-pane; failures kill the session (tmux.rs:96-129).
- has_session includes dead panes; session_live requires a non-dead pane (tmux.rs:54-94).
- One tmux server per project: `--socket` > general.socket > MX_TMUX_SOCKET > `mx-<dir>-<fnv1a32>` (main.rs:616-643); the socket is stored in each worker record (worker.rs:423).
- Multi-line send uses load-buffer/paste-buffer (-d -p) and always ends with exactly one Enter (tmux.rs:255-299).
- capture() prefers the plain screen and falls back to `-a` only when the plain capture has no alphanumerics (tmux.rs:301-324).
- sessions()/panes() return empty vectors on failure, while capture()/run() return Err (tmux.rs:34-46, 301-364).
- Worker session names are session_prefix + slug, slug truncated to 36 chars with a 4-hex hash suffix on collision (worker.rs:67-81).
- MX_TMUX_SOCKET is set in every worker environment so nested mx calls hit the parent's server (worker.rs:375); integration tests fake tmux on PATH and need no real tmux (tests/integration.rs:30-59).
