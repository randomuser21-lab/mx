# term-util-policy

## Purpose

`src/term.rs` is mx's dependency-free terminal layer: it opens `/dev/tty`, switches to the alternate screen, puts the tty in raw mode through `stty(1)`, reads input bytes, and parses them into a `Key` enum that deliberately ignores bracketed pastes. `src/util.rs` is the shared leaf module (config paths, slug/quoting, ANSI sanitizing, display-width math, atomic file writes, FNV-1a) that every other module depends on. `src/policy.rs` is the per-worker mx-tool allowlist: it parses the `--mx-tools`/`MX_TOOLS` spec, maps `mx worker` CLI subcommands to tool names, and is enforced both in the MCP server and on the command line.

## Key files

- `src/term.rs` — `/dev/tty` anchor, alt-screen/raw lifecycle, `KeyParser` (ESC/CSI/SS3/UTF-8/bracketed paste).
- `src/util.rs` — stateless helpers: config/state paths, `slugify`, `shell_quote`, `sanitize_terminal_text`, `display_width`/`clip`, `atomic_write`, `fnv1a`, `which`.
- `src/policy.rs` — `ToolPolicy` allowlist + `tool_for_command` CLI-to-tool mapping.
- `src/main.rs` — builds `Terminal`/`KeyParser` for `run_tui`; enforces the policy in `enforce_worker_policy_for`.
- `src/tui.rs`, `src/mcp.rs`, `src/worker.rs`, `src/registry.rs`, `src/mcpconfig.rs` — consumers and propagators.

## Structure & entry points

term.rs: `Terminal { saved, raw, alt, input, output }` (src/term.rs:5-11) with `new` (20), `enter_screen` (42), `leave_screen` (50), `enter_raw` (58), `leave_raw` (66), `suspend`/`resume` (79/84), `read_input` (89), `draw` (97), `size` (102), and a `Drop` that restores the tty (118). Free helpers: `stty` (127), `stty_save` (142, uses `stty -g`), `stty_size` (160, uses `stty size`, `None` when either dimension is 0). `Key` has 26 variants (181-207). `KeyParser { buf, pasting }` (209-214), `push` (220) filters `Err(())` markers, `next_key` (233) is the state machine, `consume_paste` (340) swallows paste bytes, `map_csi` (373) maps final bytes.

util.rs: `now_secs` (7), `home_dir` (14), `config_dir` (20), `global_config_path` (29), `project_state_dir` (33), `project_config_path` (37), `slugify` (41) + `fold_latin` (66), `truncate_slug` (82), `shell_quote` (95), `random_id` (120), `sanitize_terminal_text` (135), `display_safe` (190), `char_width` (204), `display_width` (278), `visible_width` (327), `clip` (347), `pad_right` (361), `human_age` (371), `shorten_path` (385), `which` (407) + `is_executable` (422), `first_token` (429), `ensure_dir` (438), `atomic_write` (445), `fnv1a` (469). There are no `#[cfg(test)]` units in this file.

policy.rs: `PARENT_ONLY = ["message_parent"]` (13), `ToolPolicy { allowed: Option<BTreeSet<String>> }` (15-19; `None` = unrestricted), `all` (22), `parse` (29), `parse_optional` (65), `from_names` (72), `is_unrestricted` (82), `allows` (86), `names` (94), `spec` (103), `is_subset_of` (111), `tool_for_command` (119).

## Behavior & data flow

TUI path: `run_tui` (src/main.rs:1593-1594) creates `Terminal` + `KeyParser`, then loops at main.rs:1607-1704 — `terminal.size()` → `tui::render` → `terminal.draw` → `terminal.read_input()` → `parser.push(&bytes)` → `tui::handle_key`. The exact byte `0x03` quits before parsing (main.rs:1683-1686). Opening a worker calls `terminal.suspend()` / `resume()` around `tmux attach` (main.rs:1744-1746) and ends with `leave_raw` (1706); `Drop` repeats the restoration (term.rs:118-125).

Terminal lifecycle: `new` opens `/dev/tty` read+write (error text `mx needs an interactive terminal`), saves `stty -g` (best effort), then enters the alt screen (paste on, cursor hidden `\x1b[?25l`, autowrap off `\x1b[?7l`, clear) and raw mode (`stty raw -echo min 0 time 1`, i.e. non-blocking reads). `size()` returns `(cols, rows)`: `stty size` yields rows/cols and is swapped at term.rs:103-105; the fallback is `$COLUMNS`/`$LINES`, else 100x30.

Policy flow at spawn: `worker::spawn` derives the inherited policy from the parent's registry record (unrestricted when there is no parent, worker.rs:221-230), parses `--mx-tools` and rejects anything not `is_subset_of` the inherited policy with `widens what this worker's parent allows` (231-244), passes it to `mcpconfig::setup_in` (272) and exports `MX_TOOLS` into the session environment (worker.rs:378, spec at 357-379). The record stores `mx_tools: None` when unrestricted, else the allowed names (427-431), and the registry writes it as a JSON array or `null` (registry.rs:378-383, parse at 313-325). Restart/restore keep the recorded policy by re-passing the joined list (worker.rs:804-806); `mx worker restart --mx-tools` overwrites it after re-parsing (600-607).

Enforcement runs in two places. MCP: `call_tool` refuses with `tool `X` is not available to this worker (allowed: …)` (mcp.rs:189-195) and `tools/list` filters both the schema list and the order from `TOOL_NAMES` (mcp.rs:507-513; declarations 491-503; identity→policy at 474-486). CLI: `enforce_worker_policy_for` (main.rs:1092-1127) skips when `MX_AGENT` is unset, when the record is unknown, or when `mx_tools` is `None`, then maps the subcommand through `tool_for_command` and either allows it or returns `may not use `TOOL`` / `may not run `mx worker SUB``. It is called for every `mx worker <sub>` (main.rs:527) and inside `cmd_spawn` (965-970).

Display path: every string drawn in the frame goes through `Line::push`, which calls `display_safe(text, false)` (tui.rs:333-347), so worker names/tasks/paths from state files cannot inject escapes; widths come from `display_width` and `clip`/`char_width` (tui.rs:340-346, 878-893).

## CLI / API surface

- `mx worker spawn --name NAME [--harness H] [--task T] [-d DIR] [--sandbox P] [--mx-tools SPEC] [--open]`; SPEC = `all` | `parent-only` | comma list (main.rs:36, 1001-1008; help verified).
- `mx worker restart NAME [--fresh] [--sandbox P|none] [--mx-tools SPEC]` (main.rs:1291-1302).
- Env vars: `MX_AGENT` (own name), `MX_PARENT` (used by `tool_for_command` to decide `message_parent` vs `message_worker`), `MX_WORKER`, `MX_TOOLS` (canonical spec, worker.rs:357-379), `MX_PROJECT`, `MX_DEPTH`, `MX_BIN`, `MX_TMUX_SOCKET`.
- `MX_TOOLS` semantics: exact spec string or `all`; `ToolPolicy::spec()` is `"all"` or BTreeSet order (alphabetical) — `read_worker,message_parent` parses and re-serializes as `message_parent,read_worker`.
- Registry JSON: `"mx_tools": ["spawn_worker","message_parent"]` or `null` (tests/integration.rs:386, 407); `mx worker list --json` emits one object per worker (main.rs:933-938).
- MCP tools/list returns only allowed tools, each as one line (mcp.rs:488-513); the Codex harness gets `enabled_tools=["message_parent"]` inside `mcp_servers.mx` (mcpconfig.rs:173-180, 314-331).
- OMP extension filters tool registration by `MX_TOOLS` (tools/mx-omp.ts:75-84); `tools/mx-pi.ts` has no `MX_TOOLS` reference and relies on the MCP server's own check.

## Invariants & gotchas

- Bracketed paste is the reason pasting text cannot fire `x`/`r`/`q`: the parser drops everything between `ESC[200~` and `ESC[201~`, including markers split across reads, and never emits `Key`s for pasted bytes (term.rs:13-17, 242-252, 340-352; tests 417-441).
- A bare `ESC` byte is emitted as `Esc` only when it is alone in the buffer (term.rs:254-258); `\x1b\x1b[A` parses as `[Esc, Up]`. `ESC (` and similar two-byte sequences become `Esc` + the second byte (verified `\x1b(B` → `[Esc, Char('('), Char('B')]`).
- CSI sequences are read until a final byte in `0x40..=0x7e`; a buffer over 32 bytes without one is discarded wholesale (term.rs:260-272), so a long bogus sequence silently drops its tail (verified `ESC[1111…abc` → `[Unknown, Char('b'), Char('c')]`).
- `map_csi` classifies by final byte, so modified keys collapse onto their base key (`ESC[1;2D` → `Left`, verified); `ESC[2~` (Insert) and F-keys are `Unknown`, and only 8 control bytes are mapped (`CtrlA/C/E/K/L/S/U/W`); Ctrl-D is `Unknown` (term.rs:305-318, 373-397).
- `read_input` returns an empty Vec on any read error or EOF (term.rs:91-94) — the TUI cannot distinguish a closed tty from an idle one.
- `leave_raw` passes the saved `stty -g` string as one argument and falls back to `stty sane` when saving failed (term.rs:66-76). Verified on a pty: `stty '-g'-string` as a single arg restores with rc 0.
- `clip`/`pad_right` budget with per-char `char_width`, not `display_width`: a multi-char cluster can overflow the requested width (`clip("❤️",1)` → width 2; `clip("👨👩",2)` leaves a dangling ZWJ; `clip("🇫🇷",1)` → width 2). Verified. `shorten_path` and `pad_right` are the callers that assume the budget holds.
- `visible_width` strips only CSI, not OSC: `visible_width("ESC]0;t BEL visible")` = 15 (verified). `display_safe` is the function that removes OSC/BEL.
- `sanitize_terminal_text` handles CSI, OSC, and `P`/`^`/`_`/`X` strings up to BEL or `ESC \`, drops C1 controls, turns tabs into 4 spaces and CR into nothing (verified `a\rb` → `ab`, `a\x1b(Bb` → `aBb`).
- `slugify` is ASCII-only by design: `日本` becomes `agent` (verified); `random_id` is a 6-hex-char value from 24 bits of `/dev/urandom` (util.rs:120-132). `atomic_write` swaps `state.json` for `state.tmp.<pid>.<id>` via `with_extension` + `sync_all` + rename, and fsyncs the parent (util.rs:445-467).
- `ensure_dir` only calls `create_dir_all` when the path does not exist, so it returns `Ok` for an existing regular file (verified against `/etc/hostname`) — callers must not treat `Ok` as proof of a directory.
- A recorded JSON `"mx_tools": []` parses to `from_names([])`, which allows nothing but has `names() == []` and `spec() == ""`, and is vacuously a subset of any parent (verified). The empty string means the opposite elsewhere: `parse_optional("")` and the OMP extension treat it as unrestricted, and `parse("")` errors (`a tool policy cannot be empty`).
- `from_names` does not validate against `TOOL_NAMES`, so a stale name keeps `allows(name) == true` while disappearing from `names()`/`spec()` (verified `from_names(["old_tool_name"])`).
- The CLI allowlist is enforced only on the `mx worker …` path and in `cmd_spawn`. Legacy spellings bypass it: as a `parent-only` worker, `mx worker list` was refused (`may not use list_workers`, exit 1) while `mx list` printed the full table with exit 0; bare `mx worker` also reaches `cmd_list` without the check (main.rs:523-527). `mx back`, `mx open`, `mx send`, `mx capture`, `mx status`, `mx kill` have no `enforce_worker_policy` call (main.rs:546-554).
- `tool_for_command` returns `None` for unknown subcommands, `open`, `restart`, and `kill`; `enforce_worker_policy_for` treats `None` as a denial (`may not run `mx worker open``, verified), so a restricted worker also loses terminal navigation.
- MCP's `policy_for` prefers the worker record and only falls back to `MX_TOOLS`, and a parse failure there yields the unrestricted policy (mcp.rs:474-486).

## Tests & verification

- Unit: term.rs has 5 tests covering arrows+UTF-8, split UTF-8, whole-paste drop, paste markers split across reads, and paste-bytes-as-commands (term.rs:399-441); policy.rs has 6 covering `parent-only`, `all`/blank, rejection of unknown/empty names, subset rules, and the send direction (policy.rs:138-192). `cargo test --offline --bin mx term::` → 5 passed; `… policy::` → 6 passed.
- Integration: `spawn_records_sandbox_and_tool_policy` (tests/integration.rs:359), `unknown_sandbox_and_tool_name_are_rejected` (410), `restricted_worker_cannot_use_other_mx_commands` (426, drives MX_AGENT/MX_PARENT env), `a_child_may_narrow_but_never_widen_its_parent_policy` (452), `mcp_hides_and_refuses_tools_outside_the_policy` (491); all 3 selected policy tests passed locally. No integration test touches term.rs.
- Scratch-root probe of the bypass (synthetic `message_parent` record in a scratch project, `MX_AGENT=probe3`): `mx worker status done` refused, legacy `mx status done` printed `probe3 done` and set the record to `done`, legacy `mx list` printed the table, and legacy `mx kill` printed `probe3 closed`.
- Full suite caveat: `cargo test --offline --bin mx` run from inside an mx worker fails 2 mcp.rs tests (`initializes_and_lists_tools`, `list_workers_returns_parseable_json`) because the worker's own `MX_AGENT`/`MX_TOOLS=message_parent` leak into `Server::new`; `env -u MX_AGENT -u MX_TOOLS cargo test --offline --bin mx` passes 96/96. Verification runs should clear mx env vars.
- Manual: `mx worker spawn --name audit --mx-tools parent-only --task x`, then `MX_AGENT=audit MX_PARENT=<parent> mx worker list` (expect refusal) vs `mx list` (bypass); `mx worker spawn --help` prints the exact SPEC grammar. Terminal behavior needs a real tty; `stty size` on a sizeless pty returns `0 0`, which is exactly what `stty_size` treats as absent.

## Facts worth putting in AGENTS.md

- `src/term.rs` writes to `/dev/tty` directly, restores via `stty -g`/`sane` in `Drop`, and enables bracketed paste so pasted text can never trigger a destructive key (term.rs:5-17, 118-125, 340-352).
- `KeyParser::push` may return zero keys for bytes already buffered; ESC-prefixed sequences that never terminate are silently discarded once the buffer passes 32 bytes (term.rs:220-231, 269-271).
- `clip`/`pad_right` count `char_width` per char while `display_width` merges clusters, so emoji/ZWJ clips can exceed the requested column budget — check `display_width` of the result (util.rs:204-325, 347-369).
- `util::ensure_dir` returns `Ok` on an existing file, and `util::atomic_write` writes through a `<name>.tmp.<pid>.<id>` sibling plus rename (util.rs:438-467).
- `util::slugify` is ASCII-only: non-Latin names collapse to `agent`, so agent/tmux names must not rely on Unicode (util.rs:41-80, verified `日本語` → `agent`).
- `ToolPolicy` stays behind `mcpconfig::TOOL_NAMES`; adding a tool means updating `TOOL_NAMES` (mcpconfig.rs:100-109), the declaration list in `tools_json` (mcp.rs:491-503), and `tool_for_command` (policy.rs:119-136).
- `ToolPolicy::spec()` serializes in alphabetical BTreeSet order while `names()` is TOOL_NAMES order; tests comparing them must not assume equality (policy.rs:94-108, verified).
- CLI policy enforcement covers `mx worker …` and `mx spawn` only; legacy `mx list`/`send`/`capture`/`status`/`kill` and bare `mx worker` skip it (main.rs:523-554, 965-970, 1092-1127).
- `MX_TOOLS` is the only policy carrier for the OMP extension, and an empty/absent value there means unrestricted (tools/mx-omp.ts:78-81; policy.rs:65-70).
- Running the test suite from inside an mx worker poisons two mcp.rs tests via inherited `MX_AGENT`/`MX_TOOLS`; unset them first (verified: 96/96 pass after `env -u MX_AGENT -u MX_TOOLS`).

