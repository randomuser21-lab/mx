# Slice 2 — Placeholder expansion & command construction (injection surface)

Project: `/home/user/multiplexeur` (Rust, zero third-party crates, binary `mx`).
You are a code REVIEWER. Read-only: do not edit `src/`, `tests/`, `README.md`. Your only write is your report file.

## Mission
Prove that user-controlled strings — task text, worker names, directory paths, config values — cannot escape into the tmux shell that runs the harness. `mx` builds one shell command line per worker and hands it to `tmux new-session`; that is the highest-value attack surface in the project.

## Read first
- `src/config.rs:267-340` — `Vars`, `expand`, `impl Harness` (`build_command`, `brief`, `prompt` handling)
- `src/util.rs:89-126` — `shell_quote`, `random_id`
- `src/worker.rs:65-260` — `spawn` (full flow: slug, session name, command assembly, env vars, `new_session` call), `restart`, `respawn_record`
- `src/tmux.rs:19-120` — `new_session` / `run` (how the command string is passed to tmux)
- `src/tmux.rs:260-330` — `send_text` / buffer path (if used for messages)
- `src/main.rs:490-563` — `cmd_spawn` (where `--task` arrives)
- `tests/integration.rs:135-206` — spawn tests (what they assert about the command line)

## Questions to answer with evidence (file:line)
1. Is `expand` single-pass? Can a task containing `{dir}` or `{task}` cause a second expansion / self-injection?
2. Is EVERY user-derived value shell-quoted exactly once before it reaches the shell? List each splice point and mark quoted / unquoted. Check for double-quoting (quoted twice → literal backslashes in the harness prompt).
3. What happens when `command` in the config contains spaces or its own flags? Is `first_token` used for the executable and the rest kept?
4. Does a task containing `;`, `&&`, `` ` ``, `$( )`, newlines, or a single quote reach the harness as literal text? Show the exact transform chain.
5. Are env vars (`MX_AGENT`, `MX_ORCHESTRATOR`, `MX_PROJECT`, ...) passed via `tmux new-session -e` or by shell prefix? Can a worker name containing `=` or newline corrupt the environment?
6. Does the brief (`brief_args` / `{brief}` placeholder) get the same quoting treatment as `{task}`? A multi-line brief through `-c developer_instructions=...` is a realistic breakage.
7. Are worker names validated (charset, length) before use in session names and file names? Cross-check `src/util.rs:39-88` `slugify`/`truncate_slug`.

## Definition of a real finding
Any path where text a user or agent supplies alters the executed shell command structure (injection), or where legitimate text (quotes, `$`, newlines, non-ASCII) is corrupted. "Could be cleaner" is not a finding.

## Output
Write `reviews/02-command-injection.md`, max 100 lines:

```
# Review — command construction
## Verdict
(1-3 lines)
## Splice table
| value | reaches | quoting | verdict |
## Findings (ranked by severity)
### [S2] Title
- file:line
- evidence: exact input → exact resulting command line
- impact
- fix
## Questions answered
## Out of scope / deferred
```

End with `mx worker status done` from your shell. Do not modify any other file.
