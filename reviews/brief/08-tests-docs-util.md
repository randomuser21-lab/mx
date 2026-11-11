# Slice 8 — Test integrity, docs drift, shared utilities

Project: `/home/user/multiplexeur` (Rust, zero third-party crates, binary `mx`).
You are a code REVIEWER. Read-only: do not edit `src/`, `tests/`, `README.md`. Your only write is your report file. You MAY run `cargo test` (report the real counts) and throwaway probes in `/tmp`.

## Mission
Determine whether the test suite actually proves the behaviour the README claims — the integration tests use a fake `tmux` script, which is the main suspicion — and whether the shared utilities underneath every module are correct.

## Read first
- `tests/integration.rs:1-432` — whole file. Focus on the fake tmux harness at the top (`mx()` helper, `write_config`, the fake script): enumerate exactly which tmux subcommands it implements and what it returns
- `src/util.rs:1-126` — `now_secs`, `home_dir`, `config_dir`, `global_config_path`, `project_state_dir`, `project_config_path`, `slugify`, `fold_latin`, `truncate_slug`, `shell_quote`, `random_id`
- `src/util.rs:127-386` — `sanitize_terminal_text`, `display_safe`, `char_width`, `display_width`, `visible_width`, `clip`, `pad_right`, `human_age`, `shorten_path`
- `src/util.rs:400-474` — `which`, `is_executable`, `first_token`, `ensure_dir`, `atomic_write`, `fnv1a`
- `README.md` (whole), `AGENTS.md` (whole), `Cargo.toml`, `.multiplexeur/config.toml`, `.multiplexeur/ORCHESTRATOR.md`
- In-crate unit tests: `src/config.rs:838-954`, `src/mcp.rs:349-392`, `src/mcpconfig.rs:250-302`, `src/term.rs` (if any), `src/registry.rs` (if any)

## Questions to answer with evidence (file:line)
1. Exactly which tmux subcommands does the fake implement, and which does the binary call? List the gap. Which real bugs are therefore untestable by this suite (capture of a full-screen pane, `switch-client`, `bind-key`, socket handling, `remain-on-exit`)?
2. `cargo test` output: how many tests, how many crates-targets, wall time? Any test that passes vacuously (asserts on canned fake output rather than real behaviour)? Name the weakest three.
3. Untested surface: `mx back`, `mx doctor` happy path, `mx orchestrator-prompt`, `mx restore` with live sessions, the whole TUI (`run_tui`, `handle_action`, `render`), `mx mcp install`. Rank by risk.
4. Docs drift: compare README "Commands" list, the `mx --help` text (`src/main.rs` HELP or similar), the actual dispatch table, and AGENTS.md tool names. Produce a table of every mismatch (documented-but-missing, implemented-but-undocumented, different spelling/flag).
5. `slugify`/`truncate_slug`/`fnv1a`: is the resulting session name guaranteed unique for realistic names? Is `slugify` injective enough that two distinct worker names cannot produce the same file stem silently (registry uses the slug for filenames)?
6. `shell_quote` vs `first_token`: are they consistent about quoting style (single vs double quotes) and about embedded single quotes? Any util function whose doc comment disagrees with its body?
7. `atomic_write`: is the temp filename unique (pid + counter + nanos)? Does it fsync? Does it preserve permissions? Can it fail leaving the target truncated?
8. `human_age`/`shorten_path`/`clip` edge cases: created=0 (epoch), future timestamps, paths shorter than the ellipsis, width 0/1.
9. Dead weight: `legacy_agents_dir` (`src/registry.rs:43`), legacy top-level command aliases, unused functions. Use `grep` to check each for call sites; list what is provably unreachable and whether removal is safe.

## Definition of a real finding
A test that cannot fail for the behaviour it names; a documented behaviour with no test at all where breakage would be silent; a doc/CLI mismatch a user would hit; a utility whose output is wrong for a stated input. "Should have more tests" alone is not a finding — name the specific untested failure.

## Output
Write `reviews/08-tests-docs-util.md`, max 120 lines:

```
# Review — tests, docs, utils
## Verdict
## Test suite reality
| area | tested? | can the test fail? | gap |
## Findings (ranked by severity)
### [S8] Title
- file:line · evidence · impact · fix
## Docs drift table
| documented | actual | file |
## Dead code
(list with call-site check)
## Questions answered
```

End with `mx worker status done` from your shell. Do not modify any other file.
