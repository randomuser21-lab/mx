# Sharp edges

Verified behaviours that are easy to get wrong. Each one cost real debugging time.

## CLI

- `-h`/`--help` is a query anywhere up to the command's free-text slot, and a
  lone `--help` in that slot is still a query: `mx capture NAME -h` and
  `mx worker send NAME --help` both print a page. Once the payload has started it
  is text, so `mx worker send NAME "fix --help"` sends that string.
- Global `--root`/`--socket` are parsed before the command; after a safe-listed command
  they are stripped from the tail. `--root=/dir` and `--socket=name` are accepted, and
  `mx tui` is on the safe list. A `--root=/x` inside a `--task` stays payload.
- Exit codes: 0 on success; errors print `mx: ...` on stderr and exit 1.
  `mx worker rm --purge` exits 1 with guidance. Several commands also exit 1 after
  producing their report, when the work it describes did not complete (the `mx
  --help` index carries the table): `mx worker wait` on a timeout with workers
  still pending, `mx worker spawn` when the task never reached the pane,
  `mx worker broadcast` when nothing was delivered, `mx worker spawn-team` on any
  partial team, `mx worker submit-result --fail` once the failure is recorded,
  `mx worker prune` when a worker could not be removed, and `mx doctor` when it
  found problems.
- The status channel `<state>/status/<stem>.status` is how a worker that cannot write
  its own record reports a status. `spawn` clears a leftover channel first, so a
  stale report is never merged into the new record. `mx worker list` and
  `mx worker children` merge the channels with the project root.
- `mx worker kill --forget NAME` and `mx worker kill NAME --forget` both work (the flag
  is no longer read as the name).
- The documented aliases (`mx list/open/capture/status/kill`) are plain
  aliases of `mx worker ...`: no verb is gated, because there is no tool policy
  any more. There are no hidden spellings: the table in
  `src/vocabulary/surface.rs` is the whole alias list, and the help page
  prints it. What still needs the caller identity is the
  channel scope and the parent link, and that is resolved by the controlling tty
  matched against tmux pane sessions (never by an exported `TMUX_PANE`), before
  the environment.
- `mx worker status NAME killed` is refused: `killed` is the record of a closed
  tmux session, and only `mx worker kill` closes one.
- A harness that stays alive while its model endpoint fails (a 404 model, an
  unreachable provider, an exhausted quota) keeps status `running`/`waiting`:
  `health` is what tells it apart. It is derived from the pane
  (`#{window_activity}` plus, past three quiet minutes, the last lines), it
  does not write `status`, and `mx worker wait` reports such a worker under
  `errors:` rather than blocking until the timeout. The one exception is a
  provider turn failure: when it stays on an unchanged screen for the whole
  `turn_retry_max` budget, mx writes `error`. Only a process that stays judges
  this (the dashboard, `wait`, `watch`, a `spawn-team` stream); `mx worker list`
  never changes a status because of what a screen says. That error is marked as inferred
  (`turn_failures` in the record), so the worker's own report still replaces it.
- The feedback box is one machine-wide file, and any worker can `mx feedback
  report` into it. Reading it back carries the opposite gate (SEC-02):
  `mx feedback list`/`ls`, `path` and `prune` refuse a caller resolved as a
  worker, so a worker may report into the box but never read or erase what other
  projects filed.

## tmux and sessions

- tmux 2.6 is the oldest that can start a worker: the launch uses
  `respawn-pane -c`, which that version added. `extended-keys` (3.2) is wanted by
  free-pi only, and a tmux without it just loses that option.
- The harness is started as `/bin/sh -c COMMAND` by the tmux *server*, not by your
  login shell. So it gets the PATH that server started with: a PATH set only in
  `config.fish` or `.zshenv` is not seen, and one you changed since is not either.
  Name the binary by its full path in `command` when that bites.
- tmux refuses a request over 16 KiB. A launch bigger than that goes through a
  private script in `<state>/launch/`, which deletes itself when the pane reads
  it (`tmux/launch.rs`). Above 128 KiB for the command or one variable, Linux
  itself refuses, and mx says so before it stops or creates anything.
- A record is written before its session exists, with a `starting` mark. While the
  mark holds, a missing session is not an exit: refresh leaves the status alone,
  `wait` counts the worker as pending, and `send`, `restart` and `restore` leave
  it alone (`restore` names it and exits 0: most often another mx is launching it).
  The launch removes the mark; one left behind by a killed mx expires after 60 s
  and goes when a refresh sees the harness, or at the next message or report.
- `undelivered` in a record means that the task must be typed and was not yet. A
  relaunch then starts over with the task. A `send` that arrives clears it, since
  the user took over; a `broadcast` does not.
- If mx dies between creating the session and starting the harness, the worker is
  left with an inert pane that runs nothing for a minute, then a dead one.
  `mx restore` sees a session and skips it; `mx worker restart NAME` repairs it.
- `mx restore` holds `<state>/restore.lock` for the whole pass. Two dashboards
  opened after a reboot do not start every worker twice: the second one waits,
  then finds the sessions the first one opened.
- tmux targets always use exact matching (`=name`, `=name:`), never prefixes:
  a prefix would attach to a sibling whose name shares the stem. Those two forms
  are built in exactly one place, `Tmux::session_target` / `Tmux::pane_target`
  (`tmux/session.rs`), which also validates the NAME first: a name carrying
  `: . , % ;`, a space or a control character splits or redirects the target
  (`=a:0` is window 0 of session `a`). Never `format!` a target by hand.
- `has_session` is true for a dead pane (`remain-on-exit` keeps output readable);
  `session_live` means a live harness. Every message path and the CLI `send` require
  `session_live`.
- There is no dashboard preview any more: attaching to a worker is the moment it
  counts as read (`dashboard/actions.rs`: "The preview is gone"). The per-session
  `#{window_activity}` map that the preview used is gone with it: the refresh pass
  still takes the `list-panes -a` sweep, but the stamps stay inside the sweep and
  reach the screen only through what they derive — `Pane.activity` -> `health`
  and `idle` on the record. The dashboard's "unchanged" predicate (DB-07) compares
  `health` and `idle` (both drawn: ` · stalled` / ` · error` / ` · idle`), never
  the raw stamp: a worker that keeps writing output moves that stamp on every
  pass, so comparing it reset the idle backoff forever and the cadence never
  left 2 s. A session absent from the sweep simply has no pane, so its health
  reads unknown and its idle flag clears.
- A record's on-disk name can differ from its filename, so the reuse memo keys on the
  directory and the file name and remembers the name it parsed, rather than assuming the
  filename is the worker name.
- The unread badge costs one `stat` per channel per worker per refresh pass even when
  nothing changed — 4000 `stat` calls at 2000 workers (measured ~13 ms when that
  figure was taken; not re-measured on the current tree). That is the price of not
  reading every outbox on the refresh path; it does not open a file until the size
  changes.
- The dashboard refresh thread is watched: when a pass is still in flight after 10 s,
  the dashboard logs it and says that the list may be stale. It does not start a second
  pass, which would block on the same call. A
  dead helper thread is respawned at most once every 5 s, logged once per incident
  (`dashboard/refresh.rs`). The respawn only exists in builds that unwind: `dist` is
  built with `panic = "abort"`, so there a panic in any thread ends mx. A slow pass
  therefore degrades to a stale list plus a log line, never to a silently stuck
  dashboard.
- `mx worker kill` closes the whole descendant subtree, deepest first; records stay as
  killed until `--forget`.
- `mx worker kill` and `prune` let a worker close its own descendants only, never a
  sibling, an ancestor or any other worker, also with `--force`. Its own session is the
  one thing `--force` unlocks: a worker that closes it dies before it can report, and
  its parent waits out the timeout with no result. The caller is resolved from the tmux
  pane, so unsetting `MX_WORKER` does not lift the rule. `mx worker restart` closes a
  session too and follows the same rule, without `--force`.
- The tmux socket recorded on the worker is the lifecycle target, not the socket
  the current command resolved. An empty recorded socket means the shared
  `default` server, so pre-migration workers stay killable and restartable.
- `mx worker spawn` records the calling worker as the new record's parent; that link is
  what the dashboard tree, `depth` and `MX_PARENT` are drawn from.
- `mx worker wait` returns as soon as **one** selected worker is finished
  (status `done`, `error`, `killed`, `paused`, `denied` or `exited`, so a crashed
  harness gives exit code 0 too), not when every worker finishes: the report names
  the finished worker and the ones still pending. Wait for the rest with
  `--pending`, or the finished one ends the next wait at once. It treats six
  seconds of unchanged output as an early end to the wait, not as completion:
  the worker stays in `pending` with an `(idle)` note while its status is still
  running. Every explicit scope (names, `--objective`, `--parent`) starts with
  `--no-idle`; pass `--idle` to opt in. `--timeout` is clamped to 1..120s. Run
  it in a background job so the agent loop does not block, and clean up
  finished workers with `mx worker kill NAME --forget`.
- Lifecycle events are deduplicated against the last event recorded for the
  same incarnation in `<state>/events.jsonl`, because refresh synthesizes
  `exited` in memory without persisting it and observes the same transition on
  every tick. Two observers that see different tmux servers log `exited` and
  `running` in turn; the hook runs for the first `exited` only, until a `send` or a
  restart. The log rotates at 4 MiB to `events.jsonl.1`; `events.state` keeps
  the last status per worker, so a rotation does not repeat events. An event that
  could not be written is recorded by the next refresh.
- The finish hook is fire-and-forget in a child process and never blocks or fails
  the status write. It runs once each time a worker finishes, so again after a
  `send` or a restart reopened it. mx has no daemon: a harness that just exits
  fires nothing until some mx command refreshes the statuses.
- `send_text` always waits 100 ms between the text keys and Enter: codex 0.169
  lost 1 in 6 back-to-back sends below 50 ms, so the gap is load-bearing. A
  `mx worker broadcast` therefore fans its sends out on at most 8
  threads - the gap is per-target, and a serial fan-out over a wide team would
  spend most of its time sleeping. The registry lock is held per send around
  find and save only; the tmux round-trip runs outside it, and the re-find
  before save is what keeps a concurrent kill from resurrecting a record.

## Boundaries and privileges

- Caller identity is the tmux pane, not the environment (SPEC-02:
  `worker::resolve_caller` returns a `Caller`, never a bare `Option`).
  It reads the controlling pty from `/proc/self/stat`, maps it to a session with
  `list-panes -a`, and only then matches a record. A worker that unsets
  `MX_AGENT`, `MX_WORKER`, `TMUX_PANE` and `MX_TMUX_SOCKET` therefore still owns
  its channel scope and its parent link; the environment is consulted only for a
  process with no controlling tty (pipes, non-Linux), and a name claimed there
  counts only when a record backs it. `commands::caller` is the only resolver.
  `MX_TMUX_SOCKET` only picks which server to ask first: a pane is trusted only
  when its tty is the caller's own, so exporting a sibling's `TMUX_PANE` cannot
  borrow its identity. A pane whose record was deleted resolves to
  `PaneWithoutRecord` and owns no channel scope (never the orchestrator's).
  Residual, assumed by DEC-C: a process that fully detaches from
  its pty (`setsid`) *and* drops the env claim is indistinguishable from an
  orchestrator and is treated as one — but warned, never silently (see the trust
  model in `docs/agent-tools.md`).
- `restore` is a spawn under another name; every verb is allowed to every
  caller, since no verb is gated.
- `util::atomic_write` keeps the target's mode. Harness config files mx rewrites
  can hold provider keys at 0600: a rewrite must not turn one into 0644.
- `tmux::configure_session` assigns `status-right` (never `-a`, which grew it by
  one fragment per restart) and runs its text through `escape_status_text`: tmux
  expands `#(...)` in an option value, and the hint embeds a config-supplied
  orchestrator name. The same chained invocation binds the prefix return key
  (`bind-key --`, so a `-`-led key name is data, not an option) and, for
  harnesses that need it, turns tmux's `extended-keys` on per session.
- `tmux::new_session` sets `history-limit 2000` on the server *before* the
  session exists: tmux reads the option when a pane is created, so a later call
  leaves the first pane at the server default (50000 lines, ~15-68 MB RSS).
- The same pass sets `status-interval 0`: the dashboard is the UI, so a status
  line redrawn on a timer is pure work. `status` itself stays on (the return
  hint lives in `status-right`) and `destroy-unattached` is **not** set: it
  kills a session the moment no client is attached, which is every mx worker.
- A worker record is read only when it is a regular file under 1 MiB: a
  symlinked or huge `workers/*.json` otherwise stalls every 2 s refresh.
- `inbox::outbox_path` replaces a name containing `/` (allowed for team names
  such as `api/v1`) with `registry::file_stem`, so the outbox stays inside
  `<dir>/sandbox/`.
  The per-worker status channel is merged only when it is a regular file under
  4 KiB; writes truncate it in place, so a temp file plus rename is never used.
- Outbound messages take the same path. `messages::append` writes the shared
  `<stem>.messages.jsonl`; when that is not writable it
  queues the line in the sender's own `sandbox/<name>/MESSAGES.jsonl` beside
  `OUTBOX.jsonl`, and `messages::drain_maildrops` delivers it on the next host
  refresh. The queue is worker-controlled, so the delivered sender is always
  the record that owns the queue, never the line's `from`. A drain claims the
  queue with a rename, parses at most 4 MiB per pass, skips an unterminated
  line longer than that, drops lines that can never be delivered (bad JSON,
  no such worker) with one warning, and leaves a batch it cannot requeue on
  disk under its claimed name; a queue past 64 MiB is ignored. A partial
  slice (a subtree listing) requeues a line whose recipient is outside it
  instead of dropping it, the same rule the status-channel merge applies.
  There is no lock-free send path: `worker::send_as` probes the registry
  lock before typing and holds a per-pane send lock across locate,
  type+Enter, the composer confirm and the final save, so a lock failure
  (for example a read-only state directory) is an error with nothing typed
  and nothing reported delivered. The maildrop queue above is only the
  fallback for the message-log append after a confirmed send, when the
  shared log itself is not writable.
- Every worker-controlled channel is read defensively: the feed counter refuses
  symlinks and skips a file over 64 MiB instead of walking it, `read_channel`
  refuses a non-regular file before and after the open, parses at most 4 MiB
  per pass, skips (and advances past) a line longer than that instead of
  reporting it forever, and resets a cursor that does not sit on a newline
  boundary, and `objective::read` reads at most 64 KiB from a regular file
  (bytes, then a lossy decode, so a cut inside a multibyte character keeps the
  rest instead of dropping the objective). `objective::write` refuses a
  document over that same 64 KiB (`MAX_OBJECTIVE_BYTES`) instead of storing
  one whose tail no worker would ever see; an oversized file that predates
  the bound is still read, cut and marked. The dashboard
  must never let a worker-chosen path turn a 2 s pass into an unbounded read.
  `inbox::append_line_path` also refuses a symlinked parent or grandparent
  under a worker's `sandbox/` tree: a worker could otherwise point
  `<dir>/sandbox` at another worker's channel. Host-owned paths are not
  checked, so relocating the state directory with a symlink still works.
  A cursor is an offset into an append-only file, monotone within one
  generation. A file replaced or truncated shorter than the stored offset is a
  new generation: the read restarts at zero with a warning and the new cursor
  primes over the monotone guard, instead of replaying the fresh file forever
  (`--reset` takes the same generation-reset path). Cursors are per
  (emitting worker, reader) and delivery is at-least-once, never
  exactly-once: a crash between delivery and commit replays the lines on
  the next read by the same reader. At `kill --forget` the outbox cursor is
  seeded at EOF on the legacy cursor and on every per-reader cursor already
  on disk, so a respawn under the same name and directory never replays its
  predecessor's lines to a reader who has read before; a reader with no
  cursor file yet reads the kept outbox from the start, exactly as a
  first-ever read does. What still cannot be told apart is a
  rewrite that keeps the same length: that stays out of contract.
- The dashboard header appends the orchestrator name after its width
  accounting, so it is sanitized explicitly; every other row goes through
  `Line::push_data`. `wrap` measures indentation in characters, not bytes: a
  U+3000 indent was swallowing the first words of a task line.

## Text, slugs, records

- `util::slugify` is ASCII-only (`日本語` becomes `worker`, the fallback), so worker
  and tmux names must stay Latin; filename and session-name derivation both rely
  on it, and a name that cannot be represented (it slugifies to the fallback
  without being literally `worker`, or it truncates) gets a `-<4 hex>` session
  suffix so two such names cannot share one session.
- Anything rendered from a record or config passes through
  `util::sanitize_terminal_text` / `display_safe`; `clip` and `display_width` share one
  cluster walk (emoji, ZWJ, flags).
- Placeholders: `{name} {task} {dir} {root} {session} {orchestrator} {parent} {brief}
  {home} {uid} {runtime} {objective} {objective_text} {model}`.
  `{model}` is expanded only in `model_args`; elsewhere it stays literal so a task
  text cannot leak it. `{uid}` is the effective uid and `{runtime}` is
  `XDG_RUNTIME_DIR`. `{objective}` is the shared objective slug, empty for a worker
  that belongs to no objective. Expansion is single-pass. An unknown placeholder in
  the config is refused when the config loads.
- OMP has no argv brief channel: `brief_args` stays `[]` (the legacy vector is
  auto-cleared at load) because `--append-system-prompt` replaces
  `.omp/APPEND_SYSTEM.md`. The capability text reaches OMP through the
  `<!-- mx:begin -->` block `mx install omp` writes into `AGENTS.md`; MX_BRIEF is
  exported for a harness-side reader a user may add, and nothing in mx reads it.
- mx installs no OMP extension: there is no `tools/mx-omp.ts` and nothing to
  refresh at spawn, so an OMP worker is driven by the `mx` CLI on PATH alone.

## Codex

- Every launch passes `--profile mx-<worker>`, a file mx writes in `$CODEX_HOME`
  that marks the worker's folder as trusted. Without it Codex asks, and the worker
  waits for nobody. With it, Codex loads the repository's `.codex/config.toml`,
  MCP servers included. The user's own `config.toml` is never touched.
- Its sandbox gets `--add-dir <state>/status` and nothing more. The state directory
  also holds `config.toml`, whose commands run outside the sandbox: opening it
  whole would be a way out.

## Resuming

- Resuming was tested with fake harnesses only; `docs/agent-tools.md` has the
  table.
- Claude Code resumes when mx finds the conversation file under
  `$CLAUDE_CONFIG_DIR` (else `~/.claude`). mx reads that variable in its own
  environment and the harness gets the tmux server's: when the two differ, the
  worker starts over.
- An OpenCode config written by an old `mx init` holds `--session ses_{session}`.
  mx drops exactly that pair at load. Any other `--session` is yours and wins.
- Pi gets `--session-dir <state>/pi/sessions/<session>/<conversation>`, and
  `--continue` on a restart. Not `--session-id`: Pi has it only since 0.76.0 and
  exits on an option it does not know. So `pi --resume` does not list the
  conversations of workers, and `kill --forget` deletes them.
- Freebuff given an unknown id with `--continue` opens the latest conversation of
  the folder, a neighbour's maybe, and free-pi exits. Neither lets the caller
  choose the id of a new conversation: do not pass one you guessed.
- mx adds a session flag for Claude Code, OpenCode and Pi only when `command` is
  that program, by its file name: a wrapper may refuse flags it does not know.
  Give a wrapper its own `resume_args`.

## Free-pi

- free-pi parses its own argv before Pi's parser runs and exits 2 on anything it
  does not document: `-e`, `--append-system-prompt`, `--session-dir` and a
  positional prompt are all "unknown argument". Never add Pi flags to the
  `freepi` harness; the launch carries none.
- mx writes no server configuration and no trust entry for free-pi. (Codex is the
  one harness it launches with the folder trusted: see above.) `mx install freepi` writes the
  project instructions block and nothing else, so a project is never pinned to
  the binary that installed it.
- The harness gets the task through `send_text` after the pane paints. The
  wait is bounded (15 s) and not a readiness signal: if the harness opens a
  consent, login or "resume?" prompt, the typed text lands there instead. Check
  `mx worker capture NAME` and the `login` rows of `mx doctor` first.
- free-pi is typed **one line**, never a bracketed paste: after a paste start
  its editor buffers every key, including Enter, until it sees the end marker,
  and the paste tmux sends here never delivers one. The prompt stays in the
  composer forever. `multiline_keys()` is false for it for this reason. A task
  too long for one `send-keys` is still pasted, just without the markers
  (`load-buffer` + `paste-buffer`, no `-p`): that is literal text, which the
  editor accepts like keys, and tmux's own `command too long` limit (a client
  request over its 16 KiB message size) never applies to a buffer.
- free-pi also **drops the first Enter** it receives after painting its TUI (it
  relaunches itself, and input reaching the previous process goes nowhere), so
  the task sat parked through one Enter and even two. `submit_presses()` is 10
  with a 1.1 s gap, which covers the ~7 s observed before a turn starts; every
  press after a successful submit is a no-op because the editor discards an
  unbound control character and an empty composer ignores Enter. This is why a
  `freepi` spawn takes ~12 s. mx also turns tmux's
  `extended-keys` on for the spawn's session (best effort: older tmux rejects
  it) because
  free-pi warns that modified Enter keys are lost otherwise. If the task is
  still on the input line after the whole burst, mx logs a warning and retypes
  it once: that is the recovery an operator used to apply by hand with
  `mx worker send NAME "..."`.
- Do not try to detect the submit from the pane: free-pi rotates an ad box and a
  credit counter, so the screen changes on its own and a "the pane moved"
  signal fires while the prompt is still parked.
- `npx -y free-pi-cli@latest` resolves and may self-update on every spawn: the
  worker's launch is network-dependent, unlike the other built-ins.
