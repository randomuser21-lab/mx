# tests-docs-tools

## Purpose

This zone covers mx's verification and packaging surface: the end-to-end HTTP-free integration suite, the two native harness extensions that mx ships (OMP and Pi), the Prime Agent session research note, the dependency-free manifest, the user-facing README, and the project-local `.omp/` extension directory. It answers "how do I know this works, and what exactly does mx install into a project?" rather than how the dashboard renders.

## Key files (path — one-line role)

- `tests/integration.rs` — 41 `#[test]`s driving the real `mx` binary against a fake `tmux` and fake `prime-agent` in `PATH`; 1546 lines.
- `tools/mx-omp.ts` — source template of the OMP extension; embedded into the binary via `include_str!`, placeholder-substituted, and written to `.omp/extensions/mx-omp.ts`.
- `tools/mx-pi.ts` — source template of the Pi extension (same substitution path), plus `.pi/mcp.json` written by `write_pi_mcp_config`.
- `.omp/extensions/mx-omp.ts` — a generated, committed copy of the OMP extension with `MX_BIN` baked in at install time (the committed copy keeps the `__MX_BIN__` sentinel and resolves from MX_BIN or PATH).
- `docs/prime-sessions.md` — 515-line probe-backed reference on Prime Agent session identity, resume, stop and status mapping; the rationale behind `src/prime.rs`.
- `Cargo.toml` — single binary `mx`, zero dependencies, release profile tuned for size/speed.
- `README.md` — the user manual (build, use, config, sandbox, tool policies, MCP).

## Structure & entry points

- Test harness: `mx()` resolves the binary via `env!("CARGO_BIN_EXE_mx")` (tests/integration.rs:6-8); `Project::new` builds a temp dir with a fake `tmux` shell script and empty session state (tests/integration.rs:17-59); `Project::run`/`run_env`/`run_stdin` scrub `MX_AGENT`, `MX_PROJECT`, `TMUX` and pin `PRIME_AGENT_CODING_AGENT_DIR` into the temp dir (tests/integration.rs:61-153).
- Fake tmux verbs implemented: `-V`, `has-session`, `new-session`, `list-sessions`, `list-panes` (only when the format contains `#{pane_dead}`), `capture-pane`, `kill-session` (tests/integration.rs:35-44). Everything else exits 0 silently, so unmocked verbs are invisible in tests.
- `with_prime(sessions, catalog)` installs a fake `prime-agent` serving `sessions --json` and `list --all --json`, recording calls, with `PRIME_STOP_FAIL` as a failure seam (tests/integration.rs:158-188).
- `mcp_call` speaks raw JSON-RPC lines to `mx mcp --root <dir>` (tests/integration.rs:328-357); `respawn_commands` extracts `respawn-pane` lines from the tmux log to assert the exact launch argv (tests/integration.rs:320-325).
- OMP extension template plumbing: `omp_extension_body` does a single `replacen` of the first `__MX_BIN__` and prepends a schema fingerprint line (src/mcpconfig.rs:16-35); `extension_fingerprint` is `fnv1a` over the template (src/util.rs:469-476).
- Pi plumbing: `write_pi_extension` (src/mcpconfig.rs:410-419), `pi_mcp_entry` (src/mcpconfig.rs:424+), `write_pi_mcp_config` merging `.pi/mcp.json` (src/mcpconfig.rs:452-465).
- Prime research maps to code: `Snapshot::discover` cwd + creation-window matching (src/prime.rs:142-185), `active_session_id` gated on `row.resident` (src/prime.rs:132-136), `status_for_row` (src/prime.rs:195-210).
- Sandboxes used by tests: `write_config` uses `command = "echo"` for claude/codex (tests/integration.rs:216-239); `write_omp_config`/`write_prime_config` set `brief = false`.

## Behavior & data flow

The suite runs `mx` as a subprocess. `Project::new` writes an executable `tmux` shim into the temp dir and prepends it to `PATH`, so every tmux call mx makes is logged to `tmux.log` and appended to a shared `timeline.log` that interleaves Prime and tmux steps for ordering assertions (tests/integration.rs:27-49). Assertions then inspect either the CLI stdout, the JSON registry dump, or the logged argv.

For OMP, mx always passes `--session-dir .multiplexeur/omp/sessions/<tmux-session>` and adds `--continue` only on restart/restore with `resume && !fresh` (src/worker.rs:273-292); the extension itself is refreshed in place before use when its fingerprint no longer matches the template, and falls back to a private copy under `.multiplexeur/omp/mx-omp.ts` when the project is read-only (src/mcpconfig.rs:354-381). For Pi, the launch is `-e .multiplexeur/pi/mx-pi.ts` plus the shared `.pi/mcp.json` (src/mcpconfig.rs:383-399).

The DONE -> `wait` path is shared: `worker::wait` clamps the timeout to 1..=120, tracks a per-worker hash of captured output, and settles a worker after six seconds of stable output (src/worker.rs:974-984, 1067-1083), which is what `docs/prime-sessions.md` line 302 and the `mx worker wait --help` page describe.

## CLI / API surface

- `mx --help` lists all commands; `mx help COMMAND` and `COMMAND --help` print the same page (src/main.rs:390-400; verified: `mx worker spawn --help`, `mx sandbox --help`, `mx restore --help`, `mx worker capture --help`).
- Verified MCP surface: `initialize` returns `serverInfo` + `instructions`, `tools/list` returns `{"tools":[...]}` filtered by policy, `tools/call` returns `{content:[{type:"text",text}],isError}`; an out-of-policy call returns `isError:true` with `tool 'X' is not available to this worker (allowed: ...)` (src/mcp.rs:137-195; reproduced against a real project directory).
- `mx worker list --json` field order is fixed by `to_json_line`: `name, harness, task, dir, session, created, updated, status, orchestrator, parent, depth, socket, prime_session_file, prime_session_id, sandbox, mx_tools` (src/registry.rs:349-380). `sandbox` is `""` and `mx_tools` is `null` when unrestricted (verified).
- The MCP `list_workers` tool wraps the same rows as `{"calling_agent":...,"parent":...,"workers":[...]}` (src/mcp.rs:270-275), while the CLI prints a bare array — the OMP extension explicitly accepts both (tools/mx-omp.ts:261-270).
- Env vars set on every worker session (src/worker.rs:357-379): `MX_AGENT`, `MX_WORKER`, `MX_AGENT_SESSION`, `MX_ORCHESTRATOR`, `MX_PROJECT`, `MX_PARENT`, `MX_DEPTH`, `MX_BRIEF`, `MX_BIN`, `MX_TMUX_SOCKET`, `MX_TOOLS`. `MX_BRIEF` is only consumed by the OMP extension (tools/mx-omp.ts:370-375).
- Socket precedence: explicit `--socket`, then `general.socket`, then `MX_TMUX_SOCKET`, then the per-project derived `mx-<name>-<hash8>` (src/main.rs:616-643). Verified: `--socket cli-sock` wins over config; `MX_TMUX_SOCKET` wins over the derived name only when no `socket` key is set.
- Global options `--root`/`-C` and `--socket` are parsed only before the command; after the first non-option word they stay in the tail (src/main.rs:645-687). Verified both orders work for `worker list`, but for `spawn`/`send` a trailing `--root` would become part of the task text.
- Timeouts: `TOOL_TIMEOUT_SEC = 130` (Codex/Pi per-call), `WAIT_WORKERS_MAX_SEC = 120`, both asserted 130 > 120 by a unit test (src/mcpconfig.rs:111-114, 1211).

## Invariants & gotchas

- The integration suite inherits the caller's environment. Run from inside an mx worker it fails: with `MX_AGENT`/`MX_WORKER` set, `mcp_spawn_records_the_calling_worker_as_parent` fails with `depth:3` and `restore_keeps_a_root_worker_rooted` re-parents `lead` to the ambient worker; with `MX_PROJECT` set, `install_codex_writes_config_once` and `install_prime_writes_the_agent_dir_not_the_project` fail with `cannot write <MX_PROJECT>/AGENTS.md: Read-only file system`. Reproduced: 4 integration + 2 unit (`src/mcp.rs`) failures inside this session's worker env, 96 + 41 pass under `env -u MX_AGENT -u MX_WORKER -u MX_PROJECT -u MX_TOOLS -u TMUX ...`. `MX_TOOLS=message_parent` alone breaks `src/mcp.rs` tools/list unit tests.
- `Project::run` removes `MX_AGENT`, `MX_PROJECT` and `TMUX` but not `MX_WORKER`, `MX_TOOLS`, `MX_ORCHESTRATOR` or `MX_DEPTH`. Exported but untested by the suite: `MX_DEPTH` (tests/integration.rs:891 sets it, then a separate bare `p.run` asserts), `MX_WORKER` (same test), `MX_TOOLS`.
- Legacy top-level aliases bypass CLI policy enforcement. `mx worker list|spawn|capture|status|wait|kill` all call `enforce_worker_policy` (src/main.rs:527, 962-970), but `mx list`, `mx spawn`, `mx capture`, `mx status`, `mx kill` dispatch straight to the command functions (src/main.rs:545-556). Verified as a `parent-only` worker: `mx worker list` refused while `mx list` printed the table, `mx capture` returned pane output, `mx spawn` created `sneak`, `mx status` and `mx kill` succeeded. Only `mx spawn` is re-guarded (inside `cmd_spawn`); the MCP surface is unaffected.
- `mx worker status done` resolves the worker from `MX_AGENT`, falling back to `MX_WORKER` (src/main.rs:1204-1209); a harness subagent that loses `MX_AGENT` still completes the right record (covered by `status_done_falls_back_to_mx_worker`).
- `restore` passes `parent: Some(record.parent)` verbatim, and `Some("")` means "root", so a restoring worker's own identity is never adopted (src/worker.rs:187-202, 793). An exported `MX_WORKER` still perturbs a plain `spawn` in that env, which is precisely what makes the suite env-sensitive.
- `spawn` infers a parent from `MX_AGENT`/`MX_WORKER` even when `MX_PROJECT`/`--root` point elsewhere; records therefore carry the ambient worker's name (verified: a fresh project spawned `parent:"tests-docs-tools"`, `orchestrator:"mx-tmux-layer"`, `socket:"mx-<dir>-<hash8>"` with no config in that project).
- `.omp/extensions/mx-omp.ts` is a build product that is committed and drift-checked by hand: the worktree copy equals `fnv1a(tools/mx-omp.ts)` = `aa9117d6d71cb8cb` prepended to the template with `__MX_BIN__` replaced once (verified byte-for-byte by reconstructing it in Python). `MX_WORKER` in the template is never substituted by mx: `grep` finds `__MX_WORKER__` only in the two template copies, so `workerName()` falls back to `MX_AGENT`/`MX_WORKER` env in practice.
- `omp_extension_body` uses `replacen(1)`, so only the declaration gets the absolute path; the second `__MX_BIN__` inside `mxBinary()` must stay a sentinel or the fallback logic silently degrades to PATH (src/mcpconfig.rs:12-20).
- Failing/incomplete surfaces are declared, not stubbed: `mx sandbox --help` names `mx sandbox test`, `--deadline/--warn-at`, `mx worker inbox`, `mx worker spawn --brief`, `mx worker rm --purge` as "Not implemented yet" (tests/integration.rs:549-573 asserts the errors contain `not implemented yet`).
- `install` writes `<root>/AGENTS.md` for prime/pi/omp (src/mcpconfig.rs:810, 836, 848, 863) — a project-only operation that fails on a read-only root; `write_instructions` is idempotent between `<!-- mx:begin -->`/`<!-- mx:end -->` markers (src/mcpconfig.rs:182-199).
- README accuracy, checked against code: the `[harnesses.omp] args = ["--model", "{model}"]` example (README.md:99) names a placeholder that does not exist — `Vars` (src/config.rs:415-430) and `expand` (src/config.rs:445-458) recognize only `name, task, dir, root, session, orchestrator, parent, brief, prime_session_file, prime_session_id, home`, and `{model}` passes through literally (verified: the launch argv contained `echo --model '{model}' x`). README.md also has a duplicated empty `## Delegation brief` heading (lines 243 and 282). Everything else spot-checked (Codex defaults, `--no-alt-screen` doctor warnings, OMP `brief_args = []`, restart semantics, `mx restore`, `mx doctor` exit code) matched code and the live binary.
- The generated `mx init` config lists harnesses in the order claude, codex, pi, prime, omp, while `Config::default` has the same order and `mx help` prints "claude, codex, prime, pi and omp" (src/main.rs:150 area; minor, cosmetic).

## Tests & verification

`cargo test --offline` runs 96 unit tests (in `src/*.rs`, none in tmux.rs/util.rs/worker.rs) and 41 integration tests. Both pass once harness-dependent variables are unset.

```sh
env -u MX_AGENT -u MX_WORKER -u MX_PROJECT -u MX_TOOLS -u MX_ORCHESTRATOR \
  -u MX_DEPTH -u MX_AGENT_SESSION -u MX_TMUX_SOCKET -u MX_BIN -u TMUX \
  cargo test --offline
```

The integration suite depends on `python3` (used to validate `list --json` parses, tests/integration.rs:730-741) and on `sh`; it does not depend on tmux, Prime, or any harness binary. Its fake tmux logs commands instead of running them, so argv-level assertions (`--mcp-config=`, `--strict-mcp-config`, `--resume <file>`, `--session-dir`, `true --die-with-parent`) are the real verification of launch wiring.

Manual verification used while writing this report (all read-only or in `/tmp`): `cargo build --offline` and `cargo build --release --offline` (both clean, 922512-byte stripped release binary), `./target/debug/mx --help`, `mx worker spawn/list/capture/status/doctor/config/orchestrator-prompt --root /tmp/...` against the same fake-tmux shim, raw JSON-RPC through `mx mcp --root`, and a byte-for-byte Python reconstruction of `.omp/extensions/mx-omp.ts`.

Known-failing test names without env scrubbing (documented, not new breakage): `mcp::tests::initializes_and_lists_tools`, `mcp::tests::list_workers_returns_parseable_json`, `mcp_spawn_records_the_calling_worker_as_parent`, `restore_keeps_a_root_worker_rooted`, `install_codex_writes_config_once`, `install_prime_writes_the_agent_dir_not_the_project`.

## Facts worth putting in AGENTS.md

- Build with `cargo build --release --offline`; zero dependencies, single `[[bin]] name = "mx"` (Cargo.toml:9-11); install with `install -m 755 target/release/mx ~/.local/bin/mx` (README.md:26-27).
- `cargo test` is environment-sensitive: unset `MX_AGENT`, `MX_WORKER`, `MX_PROJECT`, `MX_TOOLS` and `TMUX` first, or 6 tests fail (4 integration, 2 unit) for reasons unrelated to your change (tests/integration.rs:61-110; reproduced).
- The integration suite never needs tmux or a real harness: `Project::new` puts a fake `tmux` shell script first in `PATH` and asserts on the logged argv, including `respawn-pane` lines (tests/integration.rs:27-49, 320-325).
- `tools/mx-omp.ts` is a template, not the installed artifact: mx writes `.omp/extensions/mx-omp.ts` as `// mx-extension-schema: <fnv1a16>` + template with the first `__MX_BIN__` replaced (src/mcpconfig.rs:16-35); a stale copy is refreshed on spawn, with a `.multiplexeur/omp/mx-omp.ts` fallback for read-only projects (src/mcpconfig.rs:354-381).
- Editing `tools/mx-omp.ts` changes the fingerprint and invalidates every project's installed copy, which is intentional; keep `__MX_BIN__` in `mxBinary()` and `__MX_WORKER__` unchanged (src/mcpconfig.rs:12-20; tools/mx-omp.ts:16-26).
- The OMP extension filters tools at registration time from `MX_TOOLS` so a forbidden tool never enters the model's tool list, and `spawn_worker` accepts `sandbox` and `mx_tools` (tools/mx-omp.ts:75-86, 105-118, 139-140).
- Policy enforcement has a hole on the legacy aliases: use `mx worker <sub>` inside a restricted worker; `mx list`/`mx capture`/`mx status`/`mx kill` skip `enforce_worker_policy` (src/main.rs:527 vs 545-556; verified experimentally).
- `mx worker wait` caps `--timeout` at 120 s and treats six seconds of unchanged pane output as finished (src/worker.rs:981, 1067-1083); the MCP `wait_workers` schema advertises the same 120 cap (src/mcp.rs:496).
- `docs/prime-sessions.md` is the reference for Prime identity: mx persists only `prime_session_file`/`prime_session_id`, resolves `activeSessionId` on demand, and never calls `prime-agent shutdown` (docs/prime-sessions.md:87-92, 342-352; src/prime.rs:132-136).
- README.md:99's `{model}` placeholder does not exist (src/config.rs:445-458); the valid placeholders are `{task} {name} {dir} {root} {session} {orchestrator} {parent} {brief} {prime_session_file} {prime_session_id} {home}`.
