# mcp-server

## Purpose (2-4 sentences)
`src/mcp.rs` implements mx's dependency-free MCP server on stdio (`mx mcp`): line-delimited JSON-RPC 2.0 exposing eight worker tools (spawn/wait/list/read/message/set-status) so a harness delegates through tool calls, not shell commands. `src/mcpconfig.rs` is the per-harness wiring layer: it renders the MCP config or native extension each of claude, codex, prime, pi and omp is launched with, performs the persistent `mx install <harness>` / `mx mcp install` writes, and owns the shared tool-name list and the instruction prose injected into harnesses.

## Key files (path — one-line role)
- src/mcp.rs — stdio JSON-RPC server, tool dispatch, tool-policy enforcement (714 lines).
- src/mcpconfig.rs — harness wiring (`setup_in`), shared TOOL_NAMES/instructions, installers, `harness_kind` classifier (1362 lines).
- src/policy.rs — `ToolPolicy` allowlist; `tool_for_command` maps CLI subcommands to tool names for the same policy.
- src/worker.rs — spawn path calls `mcpconfig::setup_in` (272) and sets MX_AGENT/MX_WORKER/MX_TOOLS env (357-379); implements `wait`, `set_status`, `refresh_statuses` used by the MCP tools.
- src/registry.rs — `Worker` record plus the `Json` value/parser reused as the MCP value type (`mcp.rs:437`); `to_json_line` (349) serializes list output.
- src/main.rs — dispatch: `mx mcp [install]` (557-607), `mx install` (748-785), root/global-flag parsing (401-470).
- tools/mx-omp.ts, tools/mx-pi.ts — native extension templates copied/modified by mcpconfig (`__MX_BIN__` placeholder).

## Structure & entry points
- `Server { root, cfg, tmux, agent, parent, policy }` (`mcp.rs:20-31`); `Server::new` (34) reads MX_AGENT, falling back to MX_WORKER when MX_AGENT is empty/unset, plus MX_PARENT (38-43); `Server::with_identity` (60) is used when the host cannot forward env (main.rs:594-603 passes `--self`/`--parent`).
- `run` (77-95) reads stdin line by line, skips blank lines, writes one response line + flush per request; EOF ends the server with exit 0.
- `handle_line` (97-180): parse error -> `-32700` (101); non-object -> `-32600` (107); a request without an `id` key is a notification and produces no output (112-114); methods: `initialize` (116), `tools/list` (137), `tools/call` (138), `ping` -> `{}` (177), anything else -> `-32601` (178).
- `initialize` echoes the client's protocolVersion when it is one of `2024-11-05`, `2025-03-26`, `2025-06-18`, `2025-11-25` (13), otherwise answers `2025-11-25` (122-126); the result embeds `instructions` = `mcpconfig::instructions_body()` (133).
- `call_tool` (182-407) dispatches the eight tools; argument helpers `string_arg`/`optional_string_arg` (414-431) produce `isError` results, not JSON-RPC errors.
- `policy_for` (474-486) resolves the allowlist; `tools_json` (488-514) renders the declarations, filtered and ordered by `mcpconfig::TOOL_NAMES` (507-512), with a debug-only `debug_assert_eq!` tying the two lists together (504).
- `mcpconfig::setup_in` (228-405) is the per-launch entry point; `install_into_harness` (771-871) the persistent one; `harness_kind` (531-553) classifies names.
- Public surface around the zone: `mx_binary` (8), `TOOL_NAMES` (100), `WAIT_WORKERS_MAX_SEC` (112), `TOOL_TIMEOUT_SEC` (114), `prompt_note` (120), `instructions_text`/`instructions_body` (127/149), `write_instructions` (182), `McpSetup` (201), `write_codex_profile` (63), `install` (757).

## Behavior & data flow (how it works end to end)
1. `mx worker spawn` computes the tool policy (worker.rs:223-244) and calls `setup_in(root, harness, name, parent, dir, policy)` (272), which returns launch args + files per harness; envs MX_AGENT/MX_WORKER/MX_PARENT/MX_PROJECT/MX_TOOLS etc. are set on the tmux session (357-379).
2. Per harness (`setup_in`, 239 requires the kind to be omp|codex|pi|claude|prime; anything else gets empty args/files):
   - claude: private JSON file `.multiplexeur/mcp/claude-<slug>.json` with `{type,command,args,cwd,timeout}`; args `--mcp-config=<file> --strict-mcp-config --allowedTools=mcp__mx__*` (248-276); `timeout` = 130000 ms (589-593).
   - codex: no files; `-c mcp_servers.mx={command,args=["mcp","--self",NAME,"--parent",PARENT],startup_timeout_sec=10,tool_timeout_sec=130,enabled_tools=[...],default_tools_approval_mode="approve"}` plus `--no-daemon` and `--profile mx-<slug>` (298-346); `enabled_tools` is the policy in declaration order (173-180). No TOML `env` table on purpose so the worker env keeps MX_AGENT (315-321).
   - prime: merges `mcpServers.mx` into user-level `$PRIME_AGENT_CODING_AGENT_DIR/settings.json` (fallback `$PI_CODING_AGENT_DIR`, else `~/.prime/agent/settings.json`) (651-673); identity travels as `env` references `{"MX_AGENT":{"env":"MX_AGENT"}}` because Prime forwards only a short env allowlist (683-750); adds `callTimeoutMs`.
   - pi: writes `.multiplexeur/pi/mx-pi.ts` and refreshes the project `.pi/mcp.json` entry (`args=["mcp","--root",ROOT]`, `exposure:"direct"`, `timeout:130`) (383-399, 408-489); identity stays implicit through MX_AGENT/MX_PARENT inheritance.
   - omp: if `.omp/extensions/mx-omp.ts` exists and is current (fingerprint), passes it with `-e`; otherwise writes a private `.multiplexeur/omp/mx-omp.ts`, also with `-e` (347-382).
3. The harness starts `mx mcp --root R [--self NAME] [--parent NAME]`; main.rs dispatches to `Server::with_identity` when `--self` is present (including an empty value), else `Server::new` (557-607).
4. Tools execute against the registry + tmux: `spawn_worker` calls `worker::spawn` with `parent = self.agent` (229-233) and default harness from config (205-206); `list_workers` refreshes statuses with the same `refresh_statuses` as the CLI (257) and serializes with `registry::to_json_line`, wrapped as `{"calling_agent":..,"parent":..,"workers":[..]}` (270-275); `read_worker` refreshes then captures 80 lines, sanitized via `util::sanitize_terminal_text` (283-299); `message_worker`/`message_parent`/`message_children` send text and mark the target `running` (309-376); `wait_workers` delegates to `worker::wait` (390-404).
5. `mx mcp install` runs `mcpconfig::install` over `cfg.harnesses` and prints one line per harness (main.rs:557-584); `mx install <harness>` calls `install_into_harness` before the config is even loaded, so it works with a broken config (main.rs:487-490, 764-785).

## CLI / API surface (exact commands, flags, env vars, JSON shapes)
- `mx mcp [--root DIR]` — stdio server; `--self NAME`, `--parent NAME` accepted after `mcp` (main.rs:588-603). `--help` prints MCP_HELP (main.rs:266-273).
- `mx mcp install` — prints `mcp <name> ready via launch args|project config (N file(s))` or `not supported yet`; exits 1 when any harness failed (main.rs:560-584).
- `mx install claude|codex|prime|pi|omp` — persistent install; unknown flags/args are usage errors (main.rs:748-763); writes: claude `.mcp.json`+`CLAUDE.md`, codex `$CODEX_HOME/config.toml`+`AGENTS.md`, prime user settings.json+`AGENTS.md`, pi `.pi/extensions/mx-pi.ts`+`.pi/mcp.json`+`AGENTS.md`, omp `.omp/extensions/mx-omp.ts`+`AGENTS.md` (mcpconfig.rs:771-871).
- Env read: `MX_AGENT`, `MX_WORKER` (mcp.rs:38-42), `MX_PARENT` (43), `MX_TOOLS` fallback only when no worker record resolves (474-486), `MX_PROJECT` (root resolution, main.rs:698-708), `MX_TMUX_SOCKET` (main.rs:623-626). Env written by spawn: MX_AGENT/MX_WORKER/MX_AGENT_SESSION/MX_ORCHESTRATOR/MX_PROJECT/MX_PARENT/MX_DEPTH/MX_BRIEF/MX_BIN/MX_TMUX_SOCKET/MX_TOOLS (worker.rs:357-379).
- Env for config location: `CODEX_HOME` else `$HOME/.codex` (mcpconfig.rs:38-46); `PRIME_AGENT_CODING_AGENT_DIR` > `PI_CODING_AGENT_DIR` > `~/.prime/agent` (651-673).
- JSON-RPC responses are single-line strings built by hand: `success` (439), `error_response` (447), `id_json` passes numbers/strings through and everything else as `null` (456-462), `tool_result` = `{"content":[{"type":"text","text":...}],"isError":bool}` (464-470).
- Tool schemas (mcp.rs:495-502): spawn_worker{name,task required; harness,directory,sandbox,mx_tools optional}, wait_workers{names:string[], timeout_seconds:int 1..120 default 45}, list_workers{}, read_worker{name}, message_worker{name,message}, message_parent{message}, message_children{message}, set_worker_status{name,status enum running|waiting|done|error|paused|killed}.
- `wait_workers` clamps timeout to 1..=120 before calling `worker::wait` (mcp.rs:390-404; WAIT_WORKERS_MAX_SEC at mcpconfig.rs:112); TOOL_TIMEOUT_SEC=130 must stay above it (mcpconfig.rs:113-114, test 1210-1212).

## Invariants & gotchas (verified sharp edges, surprising behaviors)
- Policy is enforced twice: `tools/list` filters the declarations, and `call_tool` refuses hidden names with a "not available to this worker (allowed: ...)" error (mcp.rs:189-195; live-verified: MX_TOOLS=read_worker,message_parent hides spawn_worker and refuses `bogus`).
- Policy precedence (mcp.rs:474-486): the worker record's `mx_tools` wins; a record found without the field means `all()` — MX_TOOLS is NOT consulted then; only a missing/unreadable record falls through to MX_TOOLS; an unparsable MX_TOOLS also resolves to all.
- `--self ""` is still Some, so a codex install for a blank worker yields orchestrator identity; `identity_args` (569-584) omits `--self` entirely for blank workers, while the codex `-c` string always includes it (test asserts `"--self",""`).
- Structural `tools/call` problems (missing/empty name, non-object arguments, non-object params) are JSON-RPC `-32602` errors; tool failures (validation, tmux, registry) are `result` with `isError:true` (mcp.rs:139-175, tests 659-695). Live: bad `names` type for wait_workers and an invalid status come back as isError text.
- An `initialize` for an unknown protocol version does not error; it answers 2025-11-25 (122-126).
- `message_worker` requires only `has_session` (a dead pane passes, remain-on-exit), but `message_parent`/`message_children` require `session_live` (pane not dead) (mcp.rs:313/329/352; tmux.rs:54-59 vs 84-94). `read_worker` uses has_session and can return a final dead-pane capture; `list_workers` text reports statuses like `exited` after refresh (live-verified: "worker `lead` has no session (status: exited)").
- Live list_workers output is JSON nested inside the text content, e.g. `{"calling_agent":"orchestrator","parent":"","workers":[]}` — callers must parse the inner JSON.
- `mx mcp` needs a valid `.multiplexeur/config.toml` (Config::load before dispatch, main.rs:504): a broken config makes `mx mcp` and `mx mcp install` exit 1, while `mx install` still works (main.rs:487-490).
- Root resolution: an explicit `--root` wins; otherwise MX_PROJECT wins over cwd; `--root` placed after `mcp` is safe-listed so both positions work (main.rs:401-450, 689-724; verified live).
- `mx mcp install` writes no persistent file for codex (`0 file(s)`, "via launch args") — only `mx install codex` touches CODEX_HOME/config.toml; `mx install omp` writes into the project and takes no extension args at install time (verified live; mcpconfig.rs:813-838 vs 839-849).
- `harness_kind` matches built-ins only at word boundaries (`prime-agent`, `codex-fast`, `fast-codex` match; `company`, `pilot` stay custom) (mcpconfig.rs:531-553, tests 1215-1224).
- OMP extension staleness is detected by the marker `// mx-extension-schema: <fnv1a of tools/mx-omp.ts>`; a stale copy is rewritten in place unless the project is read-only, in which case a private copy under `.multiplexeur/omp/` is used (mcpconfig.rs:16-35, 354-381).
- Because `Server::new`/`policy_for` read process env, the mcp unit tests are environment-sensitive: with MX_TOOLS=message_parent (an mx worker's own env) `cargo test` fails `mcp::tests::initializes_and_lists_tools` and `mcp::tests::list_workers_returns_parseable_json`; with MX_* unset all tests pass (verified).

## Tests & verification (what covers this; how to manually verify)
- Unit tests in src/mcp.rs (516-714): tools list JSON validity/no newlines, names match TOOL_NAMES (no back_to_orchestrator), schemas declare every dispatch argument plus enum and the timeout maximum, initialize negotiation plus instructions (no `<!-- mx:` markers), invalid-params codes, business errors as isError, list_workers parseable JSON.
- Unit tests in src/mcpconfig.rs (873-1241) plus `rewrite_codex_tests` (1321-1362): per-harness setups, prime merge preservation (floats included), codex rewrite idempotency and root-level developer_instructions, codex profile trust entry, instructions merged once, alias classifier, timeout ordering.
- Integration tests (tests/integration.rs): `mcp_call` helper feeds real JSON-RPC lines to `mx mcp` (327-357); `mcp_hides_and_refuses_tools_outside_the_policy` (491-517); `mcp_spawn_records_the_calling_worker_as_parent` (841-872); `install_codex_writes_config_once` (969-1007); `install_prime_writes_the_agent_dir_not_the_project` (1009-1041); policy CLI tests (435-489).
- Manual server check: `printf '%s
' '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}' '{"jsonrpc":"2.0","id":2,"method":"tools/list"}' | env -u MX_AGENT -u MX_WORKER -u MX_TOOLS ./target/debug/mx mcp --root <dir-with-.multiplexeur>`.
- Full run with a scrubbed env: `env -u MX_AGENT -u MX_WORKER -u MX_TOOLS -u MX_PARENT -u MX_PROJECT cargo test --offline` -> 96 bin tests + 41 integration tests, all passing (verified twice).
- `cargo build --offline` succeeds; `mx --help`, `mx mcp --help` and `mx mcp install` were exercised live with HOME/CODEX_HOME/PRIME_AGENT_CODING_AGENT_DIR pointed at temp dirs.

## Facts worth putting in AGENTS.md (5-10 crisp bullets, each verifiable, with file refs)
- The MCP server is `mx mcp` (stdio, one JSON-RPC message per line): only `initialize`, `ping`, `tools/list` and `tools/call` exist; a message without an `id` is a notification and gets no reply (src/mcp.rs:112-114, 177-178).
- The tool set is fixed by `mcpconfig::TOOL_NAMES`: spawn_worker, wait_workers, list_workers, read_worker, message_worker, message_parent, message_children, set_worker_status (src/mcpconfig.rs:100-109).
- A worker's tool policy comes from its registry record's `mx_tools` first and `MX_TOOLS` only as fallback; hidden tools are refused by name, not just omitted from `tools/list` (src/mcp.rs:189-195, 474-486).
- `spawn_worker` records the calling worker (`--self`/MX_AGENT, else MX_WORKER) as the new worker's parent — that is what builds the dashboard tree (src/mcp.rs:38-42, 229-233).
- Per-worker wiring differs per harness: claude gets a private `.multiplexeur/mcp/claude-<slug>.json` plus `--strict-mcp-config`; codex gets `-c mcp_servers.mx=...` with `--no-daemon` and a `--profile mx-<slug>` trust layer; prime merges into user-level agent `settings.json`; pi gets `.pi/mcp.json` plus an extension; omp gets a native extension (src/mcpconfig.rs:248-382).
- `mx mcp install` only prepares/renders wiring; the persistent installs are `mx install <harness>`, which write into each harness's own config plus AGENTS.md/CLAUDE.md (src/main.rs:560-584, 748-785; src/mcpconfig.rs:771-871).
- `wait_workers` waits server-side up to 120 s (default 45), and TOOL_TIMEOUT_SEC=130 exists so harness call timeouts outlive it (src/mcp.rs:390-395; src/mcpconfig.rs:112-114).
- `mx install` and `mx sandbox --help` run before config loading and work with a broken config; `mx mcp` does not (src/main.rs:480-503).
- The mcp unit tests are env-sensitive: run them with `env -u MX_TOOLS -u MX_AGENT -u MX_WORKER cargo test`, or a worker's own MX_TOOLS=parent-only fails two tests (src/mcp.rs:616-630, 697-712).
