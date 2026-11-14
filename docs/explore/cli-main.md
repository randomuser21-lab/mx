# cli-main

## Purpose

`src/main.rs` is the whole CLI surface of mx: argv parsing, command dispatch, help pages, exit-code semantics, the per-worker mx-tool gate for CLI calls, and the dashboard event loop. Everything concrete is delegated to modules (worker, registry, tmux, tui, mcp, config, sandbox, prime); main.rs decides which module runs and with which project root and tmux socket. It also owns the TUI loop (run_tui/handle_action) while tui.rs only renders frames and decodes keys.

## Key files

- `src/main.rs` (1847 lines) — entry point, help texts, dispatch, cmd_* implementations, TUI loop.
- `src/worker.rs` — spawn/restart/kill/wait/set_status/restore/refresh_statuses called by the cmd_* wrappers.
- `src/registry.rs` — `Worker` record, list/find/save/remove, JSON serializers (`json_string` 488, `to_json_line` 349).
- `src/policy.rs` — `ToolPolicy::parse` (29) and `tool_for_command` (119) used by the CLI policy gate.
- `src/tmux.rs` / `src/term.rs` / `src/tui.rs` — tmux plumbing, raw terminal, render/handle_key consumed by run_tui.
- `src/mcp.rs` / `src/mcpconfig.rs` — `mx mcp` stdio server and `mx mcp install` / `mx install`.
- `tests/integration.rs` — end-to-end CLI tests driven through a fake tmux shim (31-53).

## Structure & entry points

- `main()` main.rs:368-377 — drops argv[0]; `run(args)` returning `Ok(code)` exits with that code, `Err(e)` prints `mx: {e}` to stderr and exits 1.
- `run()` main.rs:379-614 — dispatcher. Order matters: empty args → TUI (380-385); `-h/--help` (386-389); `help COMMAND` (392-396); `-V/--version` → `mx 0.1.0` (397-400); `extract_globals` (401); tail flag stripping for safe commands (405-472); `help_request` (476-479, before any filesystem access); `resolve_root` (480); `doctor` (481-483); `init|install|sandbox` before config load (487-503); `Config::load` + `socket_for` + `Tmux::new` (504-506); worker dispatch (519-544, policy gate at 527); legacy aliases (546-554); `mcp` (557-607); `orchestrator-prompt` (608-611); anything else `Err("unknown command ...")` with HELP on stderr (612).
- `extract_globals()` 645-687 — recognises `--root|-C`, `--socket` only before the command; `--` stops global parsing; space-separated values only.
- `resolve_root()` 689-724 — explicit root canonicalized; otherwise `MX_PROJECT` wins over cwd (701-708); otherwise walk up to the nearest `.multiplexeur/config.toml`, `.git` or `.multiplexeur` (711-722).
- `socket_for()` 616-629, `project_socket()` 633-643 — explicit `--socket` > `general.socket` > `MX_TMUX_SOCKET` > `mx-{dirname}-{fnv1a(canonical):08x}`.
- Help machinery: `HELP` 29-75; per-command pages 79-292; `command_help` 296-330 (maps up to two path tokens, incl. `workers` plural and legacy spellings); `unimplemented_worker_hint` 339-351; `help_request` 356-366.
- Commands: `cmd_restore` 726, `cmd_install` 748, `cmd_init` 864, `cmd_config` 901, `cmd_list` 916, `cmd_spawn` 962, `enforce_worker_policy` 1085, `enforce_worker_policy_for` 1092, `cmd_open` 1129, `cmd_send` 1136, `cmd_capture` 1154, `cmd_status` 1202, `cmd_back` 1224, `cmd_wait` 1246, `cmd_restart` 1271, `cmd_kill` 1320, `cmd_doctor` 1345, `find_agent` 1469, `worker_tmux` 1497, `enter_agent` 1505, `enter_session` 1517.
- TUI: `run_tui` 1542-1708 (2 s registry refresh, ~1.5 s preview, ctrl-C quits, return-key binding 1596-1600), `ActionFlow` 1710, `handle_action` 1715-1847 (Open/Spawn/Restart/Kill/Delete/Status).

## Behavior & data flow

`run` resolves root/socket once and builds one `Tmux`; every cmd_* gets that project and socket. `cmd_spawn` (962-1082) parses flags, checks the worker policy with `MX_PARENT` (965-970), then calls `worker::spawn` and prints `"{session}  {name}  {harness}"`; `--open` attaches. `cmd_list` (916-960) loads the registry, refreshes statuses with the config only when a Prime worker exists (921-931), and either prints `registry::to_json_line` items wrapped in an array (933-939) or a NAME/HARNESS/STATUS/AGE/TASK table. `cmd_capture` (1154-1189) reads a pane via tmux (requiring the session to still exist so remain-on-exit output stays readable), sanitises it, trims blank edges for humans (1191-1200) and emits `{"name","session","status","output"}` for `--json`. `cmd_status` (1202-1222) infers the worker from `MX_AGENT` or `MX_WORKER` for the one-argument form; `worker::set_status` validates the state (worker.rs:1129-1137). `cmd_wait` (1246-1269) forwards to `worker::wait` which clamps the timeout to 1-120 s (worker.rs:981) and treats six seconds of unchanged capture as idle (1083). `cmd_doctor` (1345-1461) parses the config, checks tmux, every harness binary, sandbox wrappers plus the network-isolation probe, counts tracked/live workers, and warns for Codex entries missing `-a never` or `--no-alt-screen`; any problem turns into an `Err` (exit 1). `run_tui` restores lost workers when `restore_on_start` is set, then loops: refresh registry/statuses every two seconds, capture 60 lines and show the last 24 as preview, render, decode keys, and act through `handle_action`. Errors from the TUI loop surface after `terminal.leave_raw()` (1706).

## CLI / API surface

Commands (all accept `--help`; `mx help CMD` prints the same page):

- `mx` (no args) / `mx tui|dashboard` — dashboard; without a TTY: `mx needs an interactive terminal`, exit 1.
- `mx worker list [--json]` (`mx workers`, `wrapper list|ls`); no subcommand means list (523-525).
- `mx worker spawn --name|-n N [--harness|-H H] [--task|-t T] [-d DIR] [--sandbox|-S P|none] [--mx-tools SPEC] [--open]`; the first free arg is the task (1037-1044); name defaults to `agent-{random_id}` (worker.rs:41-43), harness to `general.default_harness`.
- `mx worker open NAME` (`attach|go`), `send|message NAME TEXT` (TEXT is the joined tail, 1138), `capture|tail|read NAME [--lines|-n N] [--json]` (default 80), `status NAME STATE`, `wait [NAME...] [--timeout|-t SEC]` (default 45), `restart NAME [--fresh] [--sandbox|-S P|none] [--mx-tools SPEC]`, `kill|rm|delete NAME [--forget]`.
- Legacy top-level aliases (546-554): `list|ls`, `spawn|new`, `open|attach|go`, `send`, `capture|tail`, `status`, `back|home`, `restart`, `kill|rm`. Not aliased: `wait`, `read`, `message`, `delete` (all verified "unknown command"); `mx rest` is also not a restart alias.
- `mx init`, `mx install claude|codex|prime|pi|omp` (single arg; extra args or flags rejected, 748-763), `mx doctor`, `mx config`, `mx restore`, `mx sandbox [test]`, `mx mcp [install] [--self NAME --parent NAME]`, `mx back [SESSION]`, `mx orchestrator-prompt|prompt`, `mx --version|-V`.
- Global options `--root DIR`, `--socket NAME` (also `-C DIR`); subcommand shorts: `-n -H -t -d -S` for spawn, `-S` persist for restart, `-n`/`--lines` for capture, `-t`/`--timeout` for wait.
- Env read by main.rs: `MX_PROJECT` (root, 701), `MX_TMUX_SOCKET` (623), `MX_AGENT`/`MX_WORKER` (policy 1098, status 1206-1209), `MX_PARENT` (spawn policy 969, 1086), `MX_ORCHESTRATOR` (back 1228), `HOME`/`XDG_CONFIG_HOME` (global config, util.rs:20-31). `MX_TOOLS` is read by the MCP server (mcp.rs:483), not by main.rs.
- Worker env written by mx at spawn (worker.rs:357-379): MX_AGENT, MX_WORKER, MX_AGENT_SESSION, MX_ORCHESTRATOR, MX_PROJECT, MX_PARENT, MX_DEPTH, MX_BRIEF, MX_BIN, MX_TMUX_SOCKET, MX_TOOLS.
- JSON: `worker list --json` = array of one-line objects with 16 fields (name, harness, task, dir, session, created, updated, status, orchestrator, parent, depth, socket, prime_session_file, prime_session_id, sandbox, mx_tools — registry.rs:352-384); `capture --json` = `{"name","session","status","output"}`; `mx mcp` speaks line-framed JSON-RPC (initialize reply: protocolVersion "2025-11-25", serverInfo mx 0.1.0).
- Exit codes: 0 on success; `Err` → 1 with `mx: ` prefix; `mx sandbox test` returns `Ok(1)` with guidance (492-497); `mx help UNKNOWN` → 0 with the overview; stdout broken pipe panics (Rust default, exit 101).

## Invariants & gotchas

- The mx-tools policy gates only the worker-prefixed path (527). Legacy aliases (546-554) skip `enforce_worker_policy` entirely; verified with a record `mx_tools=["message_parent"]` and `MX_AGENT` set: `mx list`, `mx kill`, `mx status ... done`, `mx restart` all succeeded while `mx worker list|kill|restart|send|capture|wait|open` refused with "may not use ...". `mx spawn` is the exception because `cmd_spawn` re-checks (965-970).
- Policy is checked before subcommand validation, so a restricted worker gets the policy error even for `mx worker inbox` or `mx worker back` (verified: both report the gate, not "unknown subcommand").
- `help_request` (356-366) only recognises `-h/--help` as the 1st or 2nd token of the command path. Verified: `mx capture alpha -h` prints the capture page, `mx worker capture alpha -h` is payload (also pinned by the test at integration.rs:843-853), and `mx worker send reviewer --help` never hijacks.
- `--root=/dir` and equals forms are unsupported: the token is treated as an unknown command (verified).
- After a "safe" command word (405-450), the tail loop (452-471) strips `--root|-C` and `--socket` from any argument position, so `mx worker spawn --task "t --root /nonexistent"` really changes the root and fails with "cannot access /nonexistent" (verified); `spawn` and `new` are in that safe list (428-429). `send` is absent from both safe lists, so its payload survives (verified).
- `mx worker kill --forget NAME` prints `"--forget removed"` and removes nothing: `name = args.first()` (1334) becomes `--forget` while the flag scan only looks for `--forget` anywhere (1323-1335). Verified: file stayed, exit 0.
- `mx worker wait NAME bogus` never fails on unknown names; with nothing matching it prints `finished: none. pending: none. statuses:` (verified).
- Status vocabulary: `running|waiting|done|error|paused|killed` only (1203, worker.rs:1130); `exited` is display-only, synthesised by `refresh_statuses` whenever the session is missing or all panes are dead and the status is not terminal (worker.rs:699-717). Verified in list output.
- `MX_PROJECT` overrides cwd even inside the repo (verified: with MX_PROJECT set, `mx config` reported that project instead of the cwd). Integration tests scrub MX_AGENT/MX_PROJECT/TMUX (integration.rs:71-73).
- A stale `MX_TOOLS` in the environment breaks `cargo test` (`mcp::tests::initializes_and_lists_tools`, `list_workers_returns_parseable_json`) because `mcp::Server::new` reads it (mcp.rs:483). Verified: fails with `MX_TOOLS=message_parent`, passes with it unset.
- Root workers and `cmd_back`: target is the explicit arg, else `general.orchestrator_session`, else `MX_ORCHESTRATOR`; otherwise "no orchestrator session known" (1224-1244).

## Tests & verification

- Unit tests live in `src/main.rs` 787-862 (`mod install_tests`): install rejects unknown options; every help flag answers with the specific page; help flags in payload positions are left alone; missing capabilities name themselves.
- Integration suite: `tests/integration.rs` — `help_is_specific_and_survives_a_bare_project` (550), `spawn_records_sandbox_and_tool_policy` (360), `restricted_worker_cannot_use_other_mx_commands` (427), `a_child_may_narrow_but_never_widen_its_parent_policy` (453), `spawn_list_capture_and_kill` (576), `status_done_can_infer_agent_from_environment` (748), `list_json_exposes_the_parent_tree_shape` (707), plus restore/install cases. They run the real binary against a fake `tmux` script and a temp project.
- Verified in this session: `cargo build --offline` clean; `cargo test --offline` → 96 bin tests + 41 integration tests pass with `MX_AGENT/MX_WORKER/MX_TOOLS/MX_PARENT/MX_PROJECT/MX_TMUX_SOCKET` unset; `./target/debug/mx --help`, `worker --help`, `worker spawn --help`, `sandbox --help`, `config`, `doctor`, `list --json`, `init` on a broken config, alias and policy probes listed above.
- Manual checks: `mx --root DIR config` shows root and harness resolution; `mx --root DIR doctor` is the fastest environment probe; an alias/policy check needs a synthetic record in `DIR/.multiplexeur/workers/NAME.json` with `mx_tools` plus `MX_AGENT=NAME`.

## Facts worth putting in AGENTS.md

- Help is static text answered before config loading and root resolution (main.rs:476-479); `doctor/init/install/sandbox` also dispatch before `Config::load` (481-503), so they work with a broken config (verified).
- The mx-tools policy is enforced only for `mx worker ...` (main.rs:527; policy.rs:119-136); the legacy aliases at main.rs:546-554 bypass it, and `mx spawn` is the only alias that re-checks (965-970).
- Global `--root`/`--socket` are parsed before the command; after a "safe" command they are stripped from the tail (405-471), and the `--flag=value` form is not supported (verified).
- `-h/--help` is only a query in the first two path tokens (356-366): `mx capture NAME -h` prints a page; `mx worker send NAME --help` is payload.
- Exit codes: 0 success, `Err` → 1 with `mx: ` on stderr, `mx sandbox test` returns 1 with guidance, TUI without TTY returns 1, stdout broken pipe panics with 101 (all verified).
- Status accepted by `mx worker status` is `running|waiting|done|error|paused|killed` (1203); `exited` is synthesised by refresh when the session is missing/dead (worker.rs:699-717).
- Root precedence is `--root` > `MX_PROJECT` > marker walk-up (`.multiplexeur/config.toml`, `.git`, `.multiplexeur`) (689-724); socket precedence is `--socket` > `general.socket` > `MX_TMUX_SOCKET` > hash-derived `mx-{name}-{hash8}` (616-643).
- mx exports MX_AGENT, MX_WORKER, MX_AGENT_SESSION, MX_ORCHESTRATOR, MX_PROJECT, MX_PARENT, MX_DEPTH, MX_BRIEF, MX_BIN, MX_TMUX_SOCKET, MX_TOOLS into every worker session (worker.rs:357-379).
- `worker list --json` is an array of 16-field objects (registry.rs:349-393) and `capture --json` returns `{name,session,status,output}` (1178-1184); use these shapes instead of parsing the human tables.
- Running `cargo test` with `MX_TOOLS` (or MX_AGENT-style worker env) set fails two mcp unit tests; unset `MX_TOOLS` first (verified).
