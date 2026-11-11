# Review — tmux layer

## Verdict

Sound with caveats. Targeting is exact at every call site and the reported
empty-capture bug does not reproduce. The strongest real finding is
`bind_return_key`: it overwrites a server-wide prefix binding and advertises the
hint before it knows the bind worked.

## Finding: capture returns empty for full-screen panes

- **Not reproduced; premise is stale.** Orchestrator, socket `mx-...-7ac2973d`:
  `capture-pane -p -J -t '=mx-rev1:' -S -30` → 24 lines (18 alphanumeric); with
  `-a` → also 24 lines; `list-panes -a -F
  '#{session_name} alt=#{alternate_on} dead=#{pane_dead} hist=#{history_size}'`
  → every rev1..rev8 pane `alt=1 dead=0 hist=0`. My own check was blocked by the
  sandbox (`Operation not permitted` on connect); no independent observation.
- Code (`src/tmux.rs:324-340`): primary `capture-pane -p -J -t =SESSION: -S -N`
  (no `-e`), fallback `-p -J -a`, then line 340 returns the empty primary.
- Residual risk only: `-a` selects the saved normal grid and can return
  pre-launch shell text before a TUI paints; `hist=0` means `-S -N` reaches no
  scrollback. Defensive fix: gate `-a` on `#{alternate_on}`, error if both fail.

## Findings (ranked by severity)

### [S3-1] `bind_return_key` silently replaces a server-wide prefix binding

- `src/tmux.rs:215-223` · `bind-key -T prefix KEY switch-client -t =ORCH` (no
  existence check) overwrites whatever the user bound to `KEY` on the socket.
- `src/worker.rs:219` appends the hint before `src/worker.rs:221-224` attempts
  the bind, so the bar advertises the key even after a failed bind.
- `README.md:216-217` holds only for the empty case: `src/tmux.rs:211-213`
  returns before `bind-key`. Fix: check `list-keys -T prefix`, skip or warn on
  conflict; move the hint after a successful bind.

### [S3-2] `capture` turns a failed `capture-pane` into `Ok("")`

- `src/tmux.rs:324-340` · only spawn errors propagate via `?`; a nonzero exit
  (bad target, pane gone, permission) reaches line 340 and returns `Ok` with
  empty or stale stdout; `src/main.rs:608,631-635` prints it and exits 0, and
  `src/mcp.rs:190-192` returns it as `read_worker` output.
- Impact: masks a failure the user must see. Fix: `Err(stderr)` if both fail.

### [S3-3] Multi-line send has a submit race and a shared buffer name

- `src/tmux.rs:273-302` · `load-buffer -b mx-<pid>` then `paste-buffer -d -p
  -t =SESSION:`; `src/tmux.rs:309` sends `Enter` in a separate tmux invocation.
- A harness reading the paste asynchronously can consume that `Enter` before the
  block lands, or submit twice. Buffer `mx-<pid>` (`src/tmux.rs:277`) collides
  between overlapping sends from one process; the loser pastes the other message.
- Leading `-` is safe: single-line uses `send-keys -l -- text`
  (`src/tmux.rs:304`). A literal newline is deliberately routed to the paste
  path, so "text with a newline" and "two submits" are the same operation.
- Fix: unique buffer suffix; run paste and `Enter` in one invocation with `\;`.

### [S3-4] `=SESSION:` targets the active pane of the current window only

- `src/tmux.rs:272,318` · `send-keys` and `capture-pane` resolve `=SESSION:` to
  the active pane of the current window.
- `src/tmux.rs:82-92` `session_live` also checks only that window, despite its
  "at least one pane" comment. `src/worker.rs:110` creates one window, so this
  is benign today; a user-added window, or `remain-on-exit` leaving the active
  pane dead while another lives, makes send/capture hit the wrong pane or fail.
- Fix: store `#{pane_id}` at spawn and target it; use `list-panes -s`.

### [S3-5] List failures read as "no sessions" and flip workers to exited

- `src/tmux.rs:345-348`, `362-365` return `Vec::new()` on any spawn error or
  nonzero exit; `src/tmux.rs:85-91` collapses `session_live` the same way.
  `src/main.rs:797-811` then displays every worker as `exited`: a dead socket or
  permission error looks like the user closed everything.
- Fix: return `Result` from the readers; show "tmux unreachable" instead.

### [S3-6] Error classification depends on English stderr prose

- `src/tmux.rs:68-75` treats lowercased `can't find session`,
  `session not found`, `no server running` as absent. A localized or reworded
  tmux, or a socket permission error, changes the classification; any failure
  containing those substrings reads as absent.
- `src/tmux.rs:263` treats `session_state == Ok(false)` as a successful kill,
  swallowing a real failure. Fix: use exit status plus a `list-sessions`
  preflight; never parse prose.

### [S3-7] Socket identity is per canonical root, with a 32-bit hash

- `src/main.rs:243-253` derives `mx-<slug>-<8 hex>` from the canonical path;
  collisions are unhandled and two roots sharing the value share one server.
- `src/main.rs:320-331` walks up to the nearest `.git`/`.multiplexeur`, so a
  nested project without its own marker resolves to the outer socket; spawns
  then contend for `mx-<name>` and `src/worker.rs:110-115` refuses.
- `src/worker.rs:201` exports the parent socket as `MX_TMUX_SOCKET`; children
  inherit it. `--socket` still wins (`src/main.rs:226-240`).
- Fix: use the full digest or flag collisions in `mx doctor`.

### [S3-8] `remain-on-exit` failure is ignored

- `src/tmux.rs:116` discards `set-option -w ... remain-on-exit on`. On failure a
  fast-exiting harness destroys the session, so the poll at `src/tmux.rs:143-184`
  never runs and `src/tmux.rs:186-190` gives no tmux reason. Fix: check the
  status and fail the spawn with stderr.

### [S3-9] The liveness poll gives up on the first live sample, so a dead harness reports success

- `src/tmux.rs:145-162` · the `for attempt in 0..6` loop over
  `list-panes -F '#{pane_dead}'` **breaks as soon as one reading is `0`**
  (`src/tmux.rs:160-162`), which is the state during the first few milliseconds
  before `respawn-pane` replaces the idle shell. `remain-on-exit` needs that same
  moment to take effect, so the first poll essentially always reads `0` and the
  loop exits at once. The `harness exited immediately` error at
  `src/tmux.rs:166-181` is therefore dead code for the case it targets.
- Measured (**orchestrator, 20/20 runs**): `command = "true"` → `worker spawn`
  exits 0 with `mx-g  g  fake` and wall time 96-98 ms (one iteration, all five
  backoffs skipped). Same for `/bin/false`, a missing binary
  (`pane_dead=1 status=127`), `sleep 0.3`, and a spaced full command line. The
  record is stored `"status": "running"`, so `status` and MCP `read_worker` keep
  reporting a worker that never started; only `list` shows `exited`, because it
  infers from the pane.
- This is the documented failure mode of S3-8 arriving by a different route:
  even when `remain-on-exit` *does* get set, the poll has already stopped looking.
- Fix: do not break on a live sample — poll until `dead == 1` or the deadline
  elapses, and treat any `pane_dead=1` in the window as a launch failure.

## Target audit table

| call site | target string | exact? | risk |
|---|---|---|---|
| `tmux.rs:54` `has-session` | `=NAME` | exact | none |
| `tmux.rs:64` `session_state` | `=NAME` | exact | prose classification |
| `tmux.rs:84` `session_live` | `=NAME:` | session exact, pane implicit | current window only |
| `tmux.rs:108` `new-session -s` | `NAME` (creation) | n/a | caller validates |
| `tmux.rs:116` `set-option -w` | `=NAME:` | exact | ignored failure |
| `tmux.rs:119` `set-environment` | `=NAME` | exact | none |
| `tmux.rs:134` `respawn-pane` | `=NAME:` | exact | active pane only |
| `tmux.rs:200` `set-option -a` | `=NAME:` | exact | ignored failure |
| `tmux.rs:214` `bind-key ... switch-client` | `=ORCH` | exact | global key overwrite |
| `tmux.rs:235/237` `switch-client` | `=NAME` | exact | none |
| `tmux.rs:250` `attach-session` | `=NAME` | exact | none |
| `tmux.rs:262` `kill-session` | `=NAME` | exact | failure masked if absent |
| `tmux.rs:298` `paste-buffer` | `=NAME:` | exact | active pane, buffer race |
| `tmux.rs:304/309` `send-keys` | `=NAME:` | exact | active pane, Enter race |
| `tmux.rs:325/333` `capture-pane` | `=NAME:` | exact | empty-on-error, `-a` grid |

No call site uses a bare prefix target, so the `mx-a` vs `mx-ab` wrong-session
hazard is absent. Every `=` above is tmux's exact-match prefix.

## Questions answered

1. Yes: all 15 call sites use `=` (table). `=NAME:` is exact for the session but
   leaves window/pane to tmux's active-pane choice; no prefix targets exist.
2. Flags: `-p -J -S -N -t` primary, `-a` fallback, no `-e`. Empty output does not
   reproduce (`alt=1 hist=0` still returns 24 lines). `-a` reads the saved normal
   grid, a stale-content risk before the TUI paints.
3. Multi-line is `load-buffer` + `paste-buffer -d -p`; single-line is
   `send-keys -l --`, safe for a leading `-`. `Enter` is separate
   (`tmux.rs:309`): a submit race exists.
4. Formats are `#{session_name}` and `#{session_name}\t#{pane_dead}`, split on
   tab with no escaping. `mx` session names are ASCII alnum/`-`/`_`
   (`src/worker.rs:89-93`), so they are safe; a foreign name with a tab or
   newline yields bogus rows. `-F` expands literally: no format injection.
   **Correction from the orchestrator (the conclusion is right, the implication
   is not):** `-F` does not *re-expand* a `#()` that is already part of a session
   name, so reading `#S` is safe. But mx then writes that literal string into
   `status-right` (`src/tmux.rs:200`), and *that* is the expansion site. A
   session created with `-s 'victim##(touch /tmp/PF)'` stores
   `victim#(touch /tmp/PF)`; `current_session()` returns it verbatim;
   `status-right` becomes `… returns to victim#(touch /tmp/PF)` and the first
   attach creates the file (**verified**). So "no injection in the getter" is
   true and still leaves the setter exploitable — the write is the finding.
5. Yes in places: list readers and `session_live` return empty/false on any
   failure; `append_status_hint` and `remain-on-exit` ignore errors. `run`
   distinguishes spawn failure from nonzero status, but callers check only
   `status.success()`. Stderr surfaces from `new_session`, `bind_return_key`,
   `switch_client`, `send_text`, `kill_session`; list readers drop it.
6. Two projects in one tree share a root unless the nested one has a marker; the
   same project on two sockets is allowed but shares the registry, so `capture`
   against the other socket says "not running". Stable per canonical path;
   collision-free only up to a 32-bit hash plus a 20-char slug.
7. A conflict silently replaces the user's binding server-wide, and the hint is
   appended before the bind. README is true for an empty key (early return); a
   non-empty key is always global.
