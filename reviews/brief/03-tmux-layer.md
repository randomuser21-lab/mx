# Slice 3 — Tmux interaction layer

Project: `/home/user/multiplexeur` (Rust, zero third-party crates, binary `mx`). tmux 3.8 is installed.
You are a code REVIEWER. Read-only: do not edit `src/`, `tests/`, `README.md`. Your only write is your report file. You MAY run `tmux` commands in a scratch server (e.g. `tmux -L mxreview-$$ new-session -d ...`) to confirm behaviour — use a unique socket name and kill it afterwards; never touch the `default` or `mx-review` sockets.

## Mission
Audit every tmux invocation for correct targeting, output parsing, and error handling. Includes root-causing a known open bug.

## Known open bug (reported, ground truth — do not re-verify that it happens)
`mx worker capture` returns empty for full-screen harness panes (observed 2026-11-11 with codex/claude TUIs). Root-cause it from the code and say exactly which call is responsible and what the fix is.

## Read first
- `src/tmux.rs:1-413` — whole file, one impl block. Key methods: `run`, `new_session`, `session_state`, `session_live`, `sessions`, `panes`, `capture`, `send_text`, `switch_client`, `attach`, `bind_return_key`, `append_status_hint`, `kill_session`, `inside_tmux`
- `src/main.rs:226-253` — `socket_for`, `project_socket` (per-project socket naming)
- `src/main.rs:594-637` — `cmd_capture` + `trim_blank_edges`
- `src/worker.rs:65-260` — how `new_session` is called (args, `remain-on-exit`, status hint, return key)
- `src/term.rs` / `src/tui.rs` — only for how capture output is consumed, not for review

## Questions to answer with evidence (file:line)
1. Is every session/pane target using tmux's `=` exact-match prefix? Enumerate every target string and mark exact / prefix-match. Any missing `=` is a wrong-session bug (e.g. `mx-a` vs `mx-ab`).
2. `capture`: which flags are used (`-p`, `-J`, `-S`, `-e`, `-t`)? Why would a full-screen TUI yield empty? Check `-S -N` / alternate-screen behaviour, history limits, and whether `capture-pane` is aimed at the wrong pane id.
3. `send_text`: how are multi-line messages delivered (literal `send-keys -l` vs `load-buffer`/`paste-buffer`)? Does a message containing `Enter` or a line starting with `-` break? Is there a race between text and the submit key?
4. Output parsing: are `list-sessions`/`list-panes` formats unambiguous when names contain `:`, `.`, or spaces? Is the `-F` format string safe against tabs/newlines?
5. Error handling: does any method treat failure as success (e.g. `kill_session` ignoring "can't find session")? Does `run` distinguish "tmux missing" from "command failed"? Are stderr messages surfaced?
6. Sockets: two projects in the same directory tree, or the same project on two sockets — what breaks? Is `project_socket` derivation stable and collision-free (`src/main.rs:243`)?
7. Global side effects: `bind_return_key` binds a key on the whole tmux server. What happens on a key conflict, and is the README claim ("Set it to an empty string to leave your key bindings alone") true in code?

## Definition of a real finding
A tmux invocation that can act on the wrong session/pane, misparse output, mask a failure the user must know about, or return empty/wrong content for a documented operation. Reproducing with a scratch socket strengthens the finding; include the exact command.

## Output
Write `reviews/03-tmux-layer.md`, max 110 lines:

```
# Review — tmux layer
## Verdict
## Finding: capture returns empty for full-screen panes
- root cause (file:line, call, flags)
- evidence (scratch-socket command + output if reproduced)
- fix
## Findings (ranked by severity)
### [S3] Title
- file:line · evidence · impact · fix
## Target audit table
| call site | target string | exact? | risk |
## Questions answered
```

End with `mx worker status done` from your shell. Do not modify any other file.
