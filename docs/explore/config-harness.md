# config-harness

## Purpose

`src/config.rs` is mx's dependency-free TOML-subset parser, layered config store, placeholder expander, and command builder for agent harnesses. It merges a global file (`$XDG_CONFIG_HOME/multiplexeur/config.toml`, else `~/.config/multiplexeur/config.toml`) over compiled-in `Config::default()`, then a project file (`.multiplexeur/config.toml`) over that, validates the result, and renders the exact shell command line tmux will run. It also owns the text of the agent "brief" (`brief()`), the orchestrator notes (`orchestrator_instructions()`), and the template `mx init` writes (`default_config_text()`).

## Key files (path — one-line role)

- `src/config.rs` — parser (`parse`/`apply_value`), layer merge (`Config::load`/`apply`), validation (`normalize`), `expand`/`Harness::build*`, generated config/brief text; 1440 lines, 17 `#[test]`s.
- `.multiplexeur/config.toml` — the project layer actually loaded for this repo (49 lines, committed; `git diff` shows it unmodified).
- `src/util.rs:20-39` — `config_dir`/`global_config_path` (XDG) and `project_config_path` (`root/.multiplexeur/config.toml`); `util.rs:95-118` — `shell_quote`.
- `src/worker.rs:245-380` — sole production caller of `brief()`, `Harness::build_command`/`build_resume_command`, and the `Vars` construction.
- `src/sandbox.rs:20-126` — consumes `expand` and `Vars` for `[sandboxes.*]` profile paths.
- `src/main.rs` — `cmd_init` (864), `cmd_config` (901), `cmd_doctor` (1345, warns about Codex flags), `resolve_root` (689), help texts (100-260).
- `src/tui.rs:128-151` — sandbox dropdown uses index 0 = "none" overriding `default_sandbox`.

## Structure & entry points (file:line refs)

- Types: `Harness` (config.rs:5-18: name/label/command/args/prompt/brief_args/resume_args), `General` (20-40: 11 keys incl. max_depth, default_sandbox), `Sandbox` (42-57), `Config` (59-64). Layer types `GeneralLayer`/`HarnessLayer`/`SandboxLayer`/`Layer` (66-107) hold `Option`s so absence ≠ empty.
- `Config::default()` (109-192) — compiled defaults: `default_harness="claude"`, `return_key="O"`, `status_hint=true`, `session_prefix="mx-"`, `max_depth=4`, `brief=true`, `restore_on_start=false`, empty `socket`/`orchestrator_session`/`brief_extra`/`default_sandbox`; five built-in harnesses; no sandboxes.
- `Config::load(project_root)` (195-209) — global then project, `parse_file`, `apply`, `normalize`.
- `Config::apply` (211-306) — per-field Option merge; unknown harness names are appended with fallbacks (`command` → name, `label` → name, `prompt` → `"{task}"`, others empty, 266-275); unknown sandbox names get `command="bwrap"`, `read_only=["/"]`, `network=true` (296-303).
- `Config::normalize` (308-397) — reject empty harness/sandbox names or commands, empty `read_only`, unknown `default_sandbox`, unknown `default_harness`, bad `session_prefix` charset, whitespace/quote chars in `return_key`; OMP legacy `brief_args` migration (350-354); trims `default_sandbox`/`session_prefix`.
- Helpers: `harness()` (399), `sandbox()` (403), `harness_index()` (407, falls back to 0).
- `Vars` (415-430: name/task/dir/session/orchestrator/parent/root/brief/mcp_args/prime_session_file/prime_session_id/home) and `expand` (432-467: single pass, unknown `{key}` stays literal, unterminated `{` stays literal).
- `Harness::build_command` (471-473) / `build_resume_command` (477-479) / private `build` (481-510).
- Parser internals: `parse` (519-589, line-oriented, `pending` for multi-line arrays), `apply_value` (591-726, rejects unknown keys/sections with exact key list), `bracket_depth` (728), `strip_comment` (765), `split_assignment` (800), `parse_string`/`unquote` (829-858), `unescape` (860), `parse_bool` (884, strict true/false), `parse_array` (892).
- Text generators: `default_config_text` (945-1008), `toml_string_array` (1012), `orchestrator_instructions` (1020-1065), `brief` (1070-1115).
- Tests: config.rs:1117-1439 (17 tests).

## Behavior & data flow

1. `main.rs` calls `Config::load(&root)` once per command (e.g. 504, 922, 1348, 1547); `resolve_root` (main.rs:689-724) prefers explicit `--root`/`-C`, then `MX_PROJECT` (wins over cwd), then walks up from cwd to the nearest dir containing `.multiplexeur/config.toml`, `.git`, or `.multiplexeur`.
2. Load order: defaults → global file → project file. Each present key replaces the prior value; absent keys keep the earlier layer. Because `args = []` in the project file is `Some([])`, it *replaces* default args (verified: repo's config.toml:25 sets Codex args exactly; an older project copy with `args = []` would drop `-a never -s workspace-write --no-alt-screen`).
3. `normalize()` then validates; failures are fatal for every command that loaded config (exit 1, `mx: <file>: line N: ...`).
4. Spawn path (`worker.rs:245-327`): build brief text from `config::brief(&Vars{..})` (appending `brief_extra` under "Additional project instructions:"), then `Harness::build` emits `command args… mcp_args… brief_args… prompt` (each part `shell_quote`d, each template `expand`ed). Empty brief suppresses `brief_args` entirely (494-498); empty rendered prompt is omitted so the harness opens interactively (504-507). `build_resume_command` swaps the prompt for `resume_args` (499-502).
5. Env wiring: brief also travels as `MX_BRIEF` (worker.rs:369) which is how OMP receives it (`brief_args=[]`); other env vars at worker.rs:357-379.

## CLI / API surface

- `mx init` — writes `.multiplexeur/config.toml` (only when missing; existing valid file kept verbatim) and `.multiplexeur/ORCHESTRATOR.md`; a config that fails `Config::load` is backed up to `config.toml.invalid` and replaced (main.rs:864-899). Verified: fresh dir creates both files; second `init` prints "config already exists" and the file is byte-identical; broken file → backup + fresh.
- `mx config` — prints project root, project file, global file, default harness, session prefix, then `name label ok|missing command` per harness (main.rs:901-914).
- `mx doctor` — validates config, checks tmux/harness binaries/sandbox wrappers, and warns when a Codex harness lacks `-a never`-style approval or `--no-alt-screen` (main.rs:1370-1410); exit 1 only via its `Err` path (1456-1457).
- `mx sandbox --help` / `mx sandbox` — static page (main.rs:211-239); `mx sandbox test` prints "not implemented yet" and exits 1.
- Placeholders accepted by `expand`: `{name} {task} {dir} {root} {session} {orchestrator} {parent} {brief} {prime_session_file} {prime_session_id} {home}` (432-458). Sandbox path expansion additionally substitutes `{home}` via `home_dir()` before `expand` (sandbox.rs:186-206) and errors if `HOME` is unset (191). Values are never rescanned: `task = "document {dir}"` stays literal (config.rs:433-434, test 1197).
- Env vars read by config-related code: `XDG_CONFIG_HOME`, `HOME` (util.rs:14-27), `MX_PROJECT` (main.rs:701). Harness-definition keys: general (`default_harness, return_key, status_hint, session_prefix, orchestrator_session, socket, brief, brief_extra, max_depth, restore_on_start, default_sandbox`), harness (`label, command, args, prompt, brief_args, resume_args`), sandbox (`command, read_only, writable, network, extra_args`).
- TOML subset: `[general]`, `[harnesses.NAME]`, `[sandboxes.NAME]` (section names may be quoted, e.g. `[harnesses."quoted-name"]`); `key = value`; values string/int/bool/array; `#` comments; multi-line arrays OK; unknown sections/keys are hard errors; `[x]` section followed by keys under it errors as "unknown section" on first key in an Ignored section.

## Invariants & gotchas (all verified)

- Project config REPLACES per-field; `args = []` legitimately overrides non-empty defaults. Codex defaults live in code (config.rs:143-149) and in the generated template (978), and `mx init` always writes explicit `args` (regression test 1406-1419).
- `return_key = ""` is allowed (disables the tmux binding); a key with whitespace or quotes is rejected (386-395).
- `session_prefix` must be ASCII alnum/`-`/`_`; empty resets to `mx-` (371-385).
- Missing `default_harness` entry is a hard error listing available names (356-370); `normalize` is also what makes `sandbox` lookups safe.
- OMP special case: legacy `brief_args = ["--append-system-prompt", "{brief}"]` is silently cleared at load (347-354); OMP gets the brief only via `MX_BRIEF`.
- Unknown placeholder stays literal; `prompt = ""` omits the prompt argument entirely; `mx worker spawn` with no task = empty prompt = interactive harness.
- Duplicate keys in one section: last wins (verified `session_prefix` twice → second value). Unquoted values terminate at `#` (`command = my#bin` loads as `my`).
- Quote parsing is strict: the value must start and end with the same quote. `command = "echo" extra` → "unterminated string (missing closing \")"; `command = "echo" x "more"` → "unexpected text after closing quote" (837-858; both verified).
- `default_harness` not configured → error mentions ", available: …"; `default_sandbox` set but unconfigured → similar error (326-338).
- `max_depth` gates nesting at spawn (worker.rs:215-219); `restore_on_start` runs restore when the dashboard starts (main.rs:1554).
- Sandbox defaults for a new profile: `command="bwrap"`, `read_only=["/"]`, `network=true`; empty `read_only` rejected at normalize (319-324) and again at wrap (sandbox.rs:52-57).
- `harness_index` returns 0 for unknown names (407-412), so TUI always has a selectable harness.
- Config is read fresh per command; there is no cache, so editing `.multiplexeur/config.toml` takes effect on the next mx invocation.

## Tests & verification

- Unit tests in `src/config.rs:1117-1439` cover: defaults merge (1122), shell quoting of task text (1154), empty task interactive (1176), single-pass expansion (1197), literal unknown placeholders (1220), quoted command with spaces (1240), OMP legacy migration (1268), generated-config OMP guard (1286), sandbox merge/validation (1295), unknown default_sandbox (1325), empty read_only (1334), `{home}` only in sandbox paths (1343), brief/tool-name coverage (1366), Codex defaults (1396), generated args (1406), round-trip parse (1422), TOML array escaping (1434).
- `cargo test --offline --bin mx 'config::tests::'` — 17 config tests pass (the filter also matches 18 `mcpconfig::` tests, for 35 total). `cargo build --offline` clean.
- Integration tests write their own `.multiplexeur/config.toml` fixtures (tests/integration.rs:216-283, including `resume_args`/`brief=false` for Prime and OMP).
- Manual checks: `mx config` (harness list, ok/missing via `which` on the first token of `command`); `mx doctor` re-validates the config, probes binaries and sandbox wrappers, and warns when a codex harness lacks `-a never`/`--no-alt-screen` — verified: a project `args = []` override triggers both warnings while `args = ["-a","never","--no-alt-screen"]` stays silent, and doctor exits 1 when problems > 0. Use `mx --root DIR config|doctor` to inspect a specific project; `mx init` in a scratch dir dumps the generated template. A spawn dry-run does not exist; use the unit tests for command-building behavior.

## Facts worth putting in AGENTS.md

- Config layering: compiled defaults → `$XDG_CONFIG_HOME/multiplexeur/config.toml` (or `~/.config/...`) → `<root>/.multiplexeur/config.toml`; per-field Option merge (src/config.rs:195-209, 211-306).
- `args = []` in a project config overrides non-empty built-in args; Codex needs `["-a","never","-s","workspace-write","--no-alt-screen"]` or workers hang on approval / lose scrollback (src/config.rs:139-156, 1396-1419).
- `mx init` never overwrites a valid config; a config that fails to parse is backed up to `config.toml.invalid` and replaced (src/main.rs:864-899).
- Only `[general]`, `[harnesses.NAME]`, `[sandboxes.NAME]` are known; any other section or key is a load error with a "known: …" list (src/config.rs:600-724).
- Harness keys: `label, command, args, prompt, brief_args, resume_args`; general keys: `default_harness, return_key, status_hint, session_prefix, orchestrator_session, socket, brief, brief_extra, max_depth, restore_on_start, default_sandbox`; sandbox keys: `command, read_only, writable, network, extra_args` (src/config.rs:600-710).
- Placeholders: `{name} {task} {dir} {root} {session} {orchestrator} {parent} {brief} {prime_session_file} {prime_session_id} {home}`; unknown stays literal; values are never rescanned (src/config.rs:432-467).
- `prompt = "{task}"` + empty task = interactive harness; `prompt = ""` omits the prompt arg entirely; a blank brief suppresses all `brief_args` (src/config.rs:494-507).
- OMP receives the brief only through `MX_BRIEF`; `brief_args` must stay `[]`, and the legacy vector is auto-cleared at load (src/config.rs:347-354; src/worker.rs:367-369).
- `default_sandbox` must name a configured `[sandboxes.*]` profile or loading fails; `--sandbox none` (and TUI index 0) overrides it per launch (src/config.rs:326-338; src/tui.rs:1512-1517).
- `MX_PROJECT` beats cwd when resolving the project root, and `mx --root DIR` beats both (src/main.rs:689-724).
