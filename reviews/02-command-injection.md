# Review — command construction

## Verdict

Shell-level injection is closed: every value spliced into the tmux command line is single-pass
expanded and quoted exactly once by `shell_quote`, and a round-trip probe (`;`, `&&`, `$( )`,
backticks, `'`, newlines, non-ASCII) delivered byte-identical argv and created no files. Two
adjacent surfaces are not closed: tmux *format* expansion of the orchestrator name in
`status-right` (shell execution), and harness *option* parsing of a prompt beginning with `-`.

## Splice table

| value | reaches | quoting | verdict |
|---|---|---|---|
| task | harness argv (prompt, last element) | shell_quote once (config.rs:335) | literal, but option-position unguarded -> F2 |
| task | `{task}` inside args/brief_args | shell_quote once (config.rs:321,330) | correct |
| brief | brief_args argv | shell_quote once (config.rs:330) | correct; 21-line brief survived as one argv |
| mcp_args | argv | shell_quote (config.rs:324) | correct |
| command | argv[0] | shell_quote of whole string (config.rs:319) | whole string becomes one filename -> F3 |
| args[] | argv | shell_quote after expand (config.rs:321) | correct |
| dir | `tmux -c` arg, not a shell | raw argv (tmux.rs:110,136) | safe; non-UTF-8 becomes "" -> F4 |
| session | `-s`/`-t` argv | raw, charset-validated (worker.rs:88-94) | safe |
| name | env value via set-environment argv (tmux.rs:119) | raw, charset-validated (worker.rs:80-86) | safe for `=`/newline; leading `-` untested (F6) |
| orchestrator | `status-right` tmux format (tmux.rs:195-207) | raw, format-expanded | shell execution -> F1 |
| message text | buffer stdin / `send-keys -l --` (tmux.rs:279,304) | literal | correct |

## Findings (ranked by severity)

### [S2] Orchestrator name is expanded as a tmux format that runs shell commands
- `src/worker.rs:207-219` builds the hint with `format!("  mx | return: {}", orchestrator)`;
  `src/tmux.rs:195-207` passes it to `set-option -a status-right` with no `#{l:...}` literal guard.
- evidence: `MX_ORCHESTRATOR='#(touch /tmp/x/PWNED_STATUS)'` -> captured argv
  `[set-option] [-a] [-t] [=mx-st2:] [status-right] [  mx | return: #(touch /tmp/x/PWNED_STATUS)]`.
  Per `man tmux` FORMATS, `#()` is executed with `/bin/sh` and the tmux global environment.
- impact: the orchestrator string is not always typed by the user. `orchestrator_session()`
  (worker.rs:406-420) falls back to `tmux display-message -p '#S'`, so a tmux session named
  `#(curl ...|sh)` makes every later `mx spawn` run that command on each status redraw, as the
  user running tmux. `config.toml orchestrator_session` is the same channel.
- fix: wrap with the `#{l:...}` literal modifier and double `#` as `##` before splicing; or drop the
  orchestrator from `status-right`.

### [S2] A task that starts with `-` is parsed as a harness flag, not a prompt
- `src/config.rs:333-336` appends the prompt as the final argv element with no `--` terminator.
- evidence (real CLIs): `--task '--dangerously-skip-permissions and do the review'` produces
  `claude '--dangerously-skip-permissions and do the review'` ->
  `error: unknown option '--dangerously-skip-permissions and do the review'`.
  `--task '--config=approval_policy="never"'` with codex is accepted as a real config override.
  `--task '--help'` / `'--version'` silently switch the harness into help mode.
- impact: text a user or agent supplies changes which options the harness runs with (for example
  `--dangerously-skip-permissions` or `--allowedTools`). It never reaches the shell, but it does
  change command structure, and a leading-dash prompt is unrecognisable as text.
- fix: emit `--` before the prompt (config.rs:333-336), or prepend a space when the expanded prompt
  starts with `-`.

### [S2] `command` containing flags is over-quoted, contradicting README and `doctor`
- `src/config.rs:317-319` quotes the *whole* `command` as one token; `src/main.rs:718-721` and
  `src/main.rs:434` diagnose with `first_token` (util.rs:422-429), i.e. only the first word.
- evidence: `command = "fakeharness --always-approve"` -> respawn argv
  `['fakeharness --always-approve' 'hi']` -> `sh: line 1: fakeharness --always-approve: command not found`
  (respawn exit 127), while `mx doctor` prints `harness probe ok /path/fakeharness`.
  A path with spaces works (`'/tmp/x/My Tools/agent'` ran, argv `['hi']`); a path with flags does not.
- impact: README:94 advertises a full command line as `command`, `doctor` agrees, and spawn always
  fails. Legitimate configuration is broken and misdiagnosed.
- fix: quote only `first_token` and pass the remainder through `args`, or reject whitespace in
  `command` at normalize time (config.rs:212-215), stop advertising it, and make `doctor` use the
  same rule.

### [S3] Non-UTF-8 working directory is dropped to an empty `-c`
- `src/worker.rs:203` (also 160, 180) uses `dir.to_str().unwrap_or("")`.
- evidence: spawn with cwd `/tmp/mxprobe16/bad\xffdir` -> `[new-session] [-d] [-s] [mx-u2] [-c] []`
  and `[respawn-pane] ... [-c] []`. tmux treats an empty `-c` as the server cwd, so the harness
  starts in the wrong directory and `{dir}` renders empty in the brief.
- impact: legitimate (if unusual) paths are corrupted; the worker silently runs in the wrong tree.
- fix: pass `Path::as_os_str()` through to tmux (the transport already takes `AsRef<OsStr>`,
  tmux.rs:33-38) and refuse spawn when `to_str()` is `None`.

### [S3] Non-UTF-8 argv panics the CLI
- `src/main.rs:61` does `env::args().skip(1).collect()`, which unwraps.
- evidence: `mx spawn --name badutf --task t --dir <bad\xffdir>` -> exit 101,
  `called Result::unwrap() on an Err value: "/tmp/mxprobe10/bad\xFFdir"` at std env.rs:878.
- impact: crash with a Rust backtrace instead of an error message. No injection.
- fix: use `args_os()` with explicit conversion, or reject with a message.

### [S4] Non-ASCII worker names collapse to the same slug
- `src/worker.rs:80-86` accepts `c.is_alphanumeric()` (Unicode), but `slugify` (util.rs:36-59) keeps
  only ASCII and falls back to `"agent"`; `session_slug` (worker.rs:55-63) adds the hash only when
  text was truncated, not when it was dropped.
- evidence: `--name 日本語` and `--name кириллица` both produce session `mx-agent`; the second spawn
  fails with `tmux session mx-agent already exists but is not tracked`. `Ωmega` -> `mx-mega`.
- impact: collision/denial, not injection. The registry filename (`file_stem`, registry.rs:176-183)
  includes the full hash, so state files stay distinct while sessions collide.
- fix: reject non-ASCII names, or always append the hash when `slugify` drops characters.

### [S4] Leading-`-` env value reaches `set-environment` without `--` (DISPROVEN)
- `src/tmux.rs:118-119` and `src/tmux.rs:210-222` pass values as bare argv; `--name -u` is accepted
  (worker.rs:80-86) and becomes `MX_AGENT=-u`.
- evidence: captured argv `[set-environment] [-t] [=mx-x] [MX_AGENT] [-u]`.
- **Disproven by the orchestrator, tmux 3.8:** the last positional is always the value.
  `set-environment -t a MX_AGENT -u` leaves `MX_AGENT=-u` (`show-environment`), and `--` is not
  accepted at all (`command set-environment: too many arguments (need at most 2)`). End-to-end:
  `MX_ORCHESTRATOR='-u' mx … worker spawn` yields `MX_ORCHESTRATOR=-u` in the session; the same
  holds for `-t`. Nothing is unset, so nested `mx` keeps its identity. No `--` needed; no fix.
  (Related, still true: harnesses expose no `env` table at all — `[harnesses.echo.env]` is rejected
  as ``unknown key `-u` ... known: label, command, args, prompt, brief_args``.)

## Questions answered

1. `expand` is single-pass (config.rs:280-311); `{task}` = `document {dir} and {task}` stays
   literal, confirmed by probe and by config.rs:904-908. No second expansion, no self-injection.
2. Every user value is quoted exactly once; the probe shows no double-quoting (task arrived as one
   argv with `'`, `$`, backticks intact). The gaps are non-shell: argv option position (F2), tmux
   format (F1), whole-command quoting (F3).
3. `first_token` (util.rs:422) is used only by `doctor`/`config` for path lookup; `build_command`
   quotes the entire `command` string, so its flags are lost (F3).
4. Yes, literally: `a; touch /tmp/x/PWN1 && echo x` -> `probe 'a; touch ... && echo x'` -> argv
   `a; touch ... && echo x`. Same for `$( )`, backticks, newlines, non-ASCII. No file was created.
5. Via `set-environment` argv (tmux.rs:119), not a shell prefix; `=` and whitespace are rejected in
   names (worker.rs:80-86), so the environment cannot be split or reassigned. See F6 for `-`.
6. Yes. `brief_args` goes through the same `shell_quote(&expand(...))` (config.rs:328-331). A
   21-line brief arrived as one argv element (`ARGC=3`), so `-c developer_instructions=...` is safe.
7. Names: max 48 chars, charset `alnum space _ - . : / @` (worker.rs:73-86); sessions additionally
   restricted to `[A-Za-z0-9_-]` (worker.rs:88-94). Non-ASCII passes validation but is folded away (F5).

## Out of scope / deferred

- `send_text` (tmux.rs:270-312): the newline path uses `load-buffer` on stdin, the single-line path
  `send-keys -l --`; both literal, no injection. Not exhaustively fuzzed.
- Live tmux behaviour for F1 and F6 could not be reproduced: no tmux server starts in this sandbox,
  and the session socket is unreachable (`Operation not permitted`). F1 rests on the captured
  `status-right` argument plus `man tmux` FORMATS, not on observed execution.
- `socket` (config.rs:104) is user-editable config passed to `tmux -L`; treated as trusted.
- Tests only assert substrings (tests/integration.rs:149-162) and never exercise a quoting edge case.
