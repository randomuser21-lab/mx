# Slice 7 — CLI dispatch, MCP stdio server, per-harness install, OMP extension

Project: `/home/user/multiplexeur` (Rust, zero third-party crates, binary `mx`; plus one TypeScript extension).
You are a code REVIEWER. Read-only: do not edit `src/`, `tests/`, `README.md`, `tools/`. Your only write is your report file. You MAY run `mx` with `--root /tmp/mxrev7` and drive `mx mcp` over stdin to test the JSON-RPC loop: `printf '...\n' | ./target/debug/mx --root /tmp/mxrev7 mcp`. Build with `cargo build` if `target/debug/mx` is missing or stale.

## Mission
Audit the two machine-facing surfaces — the CLI argument dispatcher and the stdio MCP server — plus the config writers that install `mx` into Codex/OMP. These are what other agents (and automation) call, so a misrouted flag or an invalid JSON-RPC response silently breaks orchestration.

## Read first
- `src/main.rs:60-225` — `main`, `run`, dispatch table, the "safe commands" list in `extract_globals`
- `src/main.rs:255-335` — `extract_globals`, `resolve_root`
- `src/main.rs:358-446` — `cmd_install`, `harness_kind`, `cmd_init`, `cmd_config`
- `src/main.rs:447-563` — `cmd_list`, `cmd_spawn`
- `src/main.rs:563-637` — `cmd_open`, `cmd_send`, `cmd_capture`, `trim_blank_edges`
- `src/main.rs:699-822` — `cmd_doctor`, `find_agent`, `enter_agent`, `enter_session`, `refresh_statuses`
- `src/mcp.rs:1-274` — `Server`, `handle_line`, methods (`initialize`, `tools/list`, `tools/call`), dispatch to `worker::*`
- `src/mcp.rs:274-348` — arg helpers, `success`, `error_response`, `id_json`, `tool_result`
- `src/mcpconfig.rs:1-302` — `mx_binary`, `prompt_note`, `instructions_text`, `write_instructions`, `McpSetup`, `setup`, `toml_string`, `install`, `install_into_harness`
- `tools/mx-omp.ts:1-256` — whole file: `MX_BIN` rewrite, `mxBinary`, `runMx`, tool registrations, abort handling
- `AGENTS.md` (root) — the tool names the brief advertises

## Questions to answer with evidence (file:line)
1. `extract_globals`: for a command NOT in the safe list, `--root` from a task string is stripped/ignored — show the exact rule and two failures it produces (a real flag swallowed, or a task containing `--root` mangled). Is `--socket` treated consistently?
2. Does every documented command exist and behave as documented? Cross-check `README.md` "Commands" and `mx --help` against the dispatch table; list mismatches. `mx restore`, `mx mcp install`, `mx install codex|omp`, `mx doctor`, `mx orchestrator-prompt` — test each for a non-zero exit and message when prerequisites are missing.
3. MCP protocol correctness: response to `initialize`, `tools/list`, `tools/call`; behaviour for unknown method, malformed JSON, missing `id` (notification), `id: null`, `id` as float/string, and batched arrays. Does the loop handle EOF, a line without `\n`, and an oversized line? Is every response a single line of valid JSON?
4. `tools/call` errors: does a failing tool return `isError: true` inside a successful JSON-RPC result (correct) or a JSON-RPC error (wrong for tools)? Quote the code.
5. `tools_json` (src/mcp.rs:336-348) vs AGENTS.md vs `tools/mx-omp.ts`: same tool set, same names? AGENTS.md advertises `read_worker`, `message_worker`, `message_parent`, `message_children`, `set_worker_status` — confirm each is implemented in BOTH surfaces and that arities match.
6. `mcpconfig::setup`: is it idempotent (run twice → one entry)? Does `install codex` honour `CODEX_HOME`? Does the TOML it writes survive values containing quotes/newlines (`toml_string`)? Does `write_instructions` append or duplicate the mx block in `AGENTS.md` (test exists — check it proves the real property)?
7. `tools/mx-omp.ts`: is `spawn_worker` able to hang forever (no timeout)? Is the child killed on abort? Does `MX_BIN === "__MX_BIN__"` fall back correctly when installed? Are results truncated safely?
8. `cmd_capture --json`: is the JSON escaped correctly (the project's own `json_string`)? Does `--lines` interact correctly with `trim_blank_edges`?

## Definition of a real finding
A documented command/tool that is missing or behaves differently; an input that makes the CLI misroute or the MCP server emit invalid JSON or crash; an install step that is not idempotent or writes broken TOML. Include exact commands and observed output.

## Output
Write `reviews/07-cli-mcp.md`, max 120 lines:

```
# Review — CLI & MCP
## Verdict
## Findings (ranked by severity)
### [S7] Title
- file:line · repro command · observed vs expected · impact · fix
## Surface parity matrix
| tool | mcp.rs | mx-omp.ts | AGENTS.md | matches? |
## Probe transcript
(short: command → output, for the protocol and install checks)
## Questions answered
```

End with `mx worker status done` from your shell. Do not modify any other file.
