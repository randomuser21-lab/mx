# Sharp edges

Verified behaviours that are easy to get wrong. Each one cost real debugging time.

## CLI

- `-h`/`--help` is honoured only in the first two tokens of the command path:
  `mx capture NAME -h` prints a help page, but `mx worker send NAME --help` sends
  `"--help"` as payload.
- Global `--root`/`--socket` are parsed before the command; after a safe-listed command
  they are stripped from the tail. `--root=/dir` and `--socket=name` are accepted, and
  `mx tui` is on the safe list. A `--root=/x` inside a `--task` stays payload.
- Exit codes: 0 on success; errors print `mx: ...` on stderr and exit 1. `mx worker
  rm --purge` exits 1 with guidance.
- `mx sandbox test [NAME] [--json]` starts a throwaway worker in every profile (or
  NAME) and reports the launch, the worker directory, the read-only `.mx`
  and the writable status channel, then removes the worker and its temp directory.
  With no profile configured it tests nothing and exits 1, so a script cannot read
  "no profiles" as verified isolation. `mx doctor` validates the wrapper binary and
  the network probe; only this proves a profile actually starts.
- The status channel `.mx/status/<stem>.status` is created by
  `sandbox::wrap` and bound read-write. `spawn` clears a leftover channel *before*
  the sandbox resolves, never after: deleting it later removes the bind source and
  every sandboxed launch dies inside bwrap. `mx worker list` and `mx worker children`
  merge the channels with the project root, with or without a Prime worker.
- `mx worker kill --forget NAME` and `mx worker kill NAME --forget` both work (the flag
  is no longer read as the name).
- The legacy aliases (`mx list/open/send/capture/status/kill`) go through the same
  mx-tools gate as `mx worker ...`; `mx back` is gated as `navigate`. The caller is
  identified by its tmux pane (`MX_TMUX_SOCKET` plus `TMUX_PANE`) before the
  environment, so unsetting MX_AGENT/MX_WORKER does not lift the gate.
- `MX_TOOLS` is not authoritative: the MCP server and the CLI gate read the policy
  from the host-side worker record. Inside a sandbox `.mx` is read-only,
  with two writable exceptions: the status channel and the worker's own harness
  state directory (see "Boundaries and privileges").
- `network = false` unshares the network namespace, which drops loopback too. A
  harness whose model endpoint is on `127.0.0.1` (OMP's local proxy, for one)
  cannot reach it. `loopback = [PORT, ...]` in the profile reopens exactly those
  ports over a unix socket (`mx sandbox bridge-out` on the host, `bridge-in`
  inside); nothing else is reachable and no egress is added. Without the key the
  worker now reports `health: "error"` with the connection refused instead of
  idling silently.
- `mx worker status NAME killed` is refused: `killed` is the record of a closed
  tmux session, and only `mx worker kill` closes one.
- A harness that stays alive while its model endpoint fails (a 404 model, an
  unreachable provider, an exhausted quota) keeps status `running`/`waiting`:
  `health` is what tells it apart. It is derived from the pane
  (`#{window_activity}` plus, past three quiet minutes, the sanitized tail), it
  never writes `status`, and `mx worker wait` reports such a worker under
  `errors:` rather than blocking until the timeout.
- The feedback box is one machine-wide file outside the mx-tools policy, so a
  `--mx-tools none` worker can still `mx feedback report`. `mx feedback prune` is
  the exception: it rewrites that file, so it is the orchestrator's alone.

## tmux and sessions

- tmux targets always use exact matching (`=name`, `=name:`), never prefixes:
  a prefix would attach to a sibling whose name shares the stem.
- `has_session` is true for a dead pane (`remain-on-exit` keeps output readable);
  `session_live` means a live harness. Every message path and the CLI `send` require
  `session_live`.
- `window_activity` (the dashboard's preview clock) has one-second resolution and is
  absent for a gone session; the preview re-reads on a one-in-four resync cadence so a
  pane that wrote twice inside one second cannot stay stale.
- A record's on-disk name can differ from its filename, so the reuse memo keys on the
  directory and the file name and remembers the name it parsed, rather than assuming the
  filename is the worker name.
- The unread badge costs one `stat` per channel per worker per refresh pass even when
  nothing changed — 4000 `stat` calls, ~13 ms of the refresh thread, at 2000 workers.
  That is the price of not reading every outbox on the 2 s path; it does not open a file
  until the size changes.
- `mx worker kill` closes the whole descendant subtree, deepest first; records stay as
  killed until `--forget`.
- `mx worker kill` refuses a target whose subtree contains the caller: a worker that
  closes its own session (or an ancestor's) dies before it can report, and its parent
  waits out the timeout with no result. The caller is resolved from the tmux pane, so
  unsetting `MX_WORKER` does not lift the guard; `--force` is the explicit override.
- The tmux socket recorded on the worker is the lifecycle target, not the socket
  the current command resolved. An empty recorded socket means the shared
  `default` server, so pre-migration workers stay killable and restartable.
- `spawn_worker` records the calling worker as the new record's parent; that link is
  what the dashboard tree, `depth` and `MX_PARENT` are drawn from.
- `mx worker wait` treats six seconds of unchanged output as an early end to
  the wait, not as completion: the worker stays in `pending` with an `(idle)`
  note while its status is still running. Every explicit scope (names,
  `--objective`, `--parent`) starts with `--no-idle`; pass `--idle` to opt in.
  `--timeout` is clamped to 1..120s.
- `send_text` always waits 100 ms between the text keys and Enter: codex 0.169
  lost 1 in 6 back-to-back sends below 50 ms, so the gap is load-bearing. A
  `message_objective` broadcast therefore fans its sends out on at most 8
  threads - the gap is per-target, and a serial fan-out over a wide team would
  spend most of its time sleeping. The registry lock is held per send around
  find and save only; the tmux round-trip runs outside it, and the re-find
  before save is what keeps a concurrent kill from resurrecting a record.

## Boundaries and privileges

- Caller identity is the tmux pane, not the environment. `worker::caller_identity`
  reads the controlling pty from `/proc/self/stat`, maps it to a session with
  `list-panes -a`, and only then matches a record. A worker that unsets
  `MX_AGENT`, `MX_WORKER`, `TMUX_PANE` and `MX_TMUX_SOCKET` therefore keeps its
  `--mx-tools` policy; the environment is consulted only for a process with no
  controlling tty (pipes, non-Linux). Both the CLI gate and `mx mcp` use this
  resolver. Residual: a process that fully detaches from its pty (`setsid`) is
  indistinguishable from an orchestrator. Do not run an untrusted harness
  outside a sandbox and expect the tool policy to contain it.
- A sandbox binds one file from `/tmp/tmux-<uid>`: this project's server socket.
  Every other socket present at launch is masked with `--ro-bind /dev/null`.
  Binding the whole directory let a worker drive the user's other tmux servers,
  including the orchestrator's shell. A foreign server started after the
  sandbox is up is not masked; the read-only root still keeps the directory
  itself unwritable from inside.
- `restore`, `init`, `install`, `mcp install` and `sandbox test` have no MCP
  tool, so the policy map denies them to a restricted worker. `restore` and
  `sandbox test` are spawns under another name and are gated as `spawn_worker`.
- `util::atomic_write` keeps the target's mode. Nine provider-key files are the
  reason: a rewrite must not turn a 0600 file into 0644.
- `tmux::set_status_hint` assigns `status-right` (never `-a`, which grew it by
  one fragment per restart) and runs its text through `escape_status_text`: tmux
  expands `#(...)` in an option value, and the hint embeds a config-supplied
  orchestrator name.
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
  The per-worker status channel and the per-worker harness state directories
  (`harness::state_paths`: omp's session dir, the jcode socket directory) are
  the only exceptions to the read-only `.mx`. They are created on the
  host and bound read-write *after* the read-only bind of the state dir, because
  bwrap applies mounts in order and an earlier rw bind is overwritten by the
  later ro bind. omp and jcode otherwise log EROFS on every write and omp never
  starts. The status channel is prepared as a regular file before the bind (a
  symlink would hand over its target) and merged only when regular and under
  4 KiB. Writes truncate that file in place: inside the sandbox its directory
  is read-only, so a temp file plus rename cannot work.
- A profile's `loopback = [PORT, …]` is the only hole in an isolated network,
  and it is per port: mx binds a unix socket into the sandbox and prefixes the
  harness command with `mx sandbox bridge-in`, while a host-side
  `mx sandbox bridge-out` relays that socket to `127.0.0.1:PORT`. No egress is
  added and `--unshare-net` stays, so a worker can reach exactly the declared
  local services (its model provider on 8080, say) and nothing else. The socket
  is unlinked when the relay ends; a stale file is replaced at the next spawn.
  Without the key, a harness whose provider is on the host loopback fails with
  `connection refused` and now surfaces as `health: "error"` in `list --json`
  instead of idling silently.
- Outbound messages take the same path. `messages::append` writes the shared
  `<stem>.messages.jsonl`; when that is not writable (sandboxed sender) it
  queues the line in the sender's own `sandbox/<name>/MESSAGES.jsonl` beside
  `OUTBOX.jsonl`, and `messages::drain_maildrops` delivers it on the next host
  refresh. The queue is worker-controlled, so the delivered sender is always
  the record that owns the queue, never the line's `from`. A drain claims the
  queue with a rename, parses at most 4 MiB per pass, skips an unterminated
  line longer than that, drops lines that can never be delivered (bad JSON,
  no such worker) with one warning, and leaves a batch it cannot requeue on
  disk under its claimed name; a queue past 64 MiB is ignored. `mx worker
  send` from inside a sandbox also skips the record write (`updated`), because
  the registry lock is a host-side write. An unwritable registry takes the
  same lock-free path on the host, which loses only that timestamp write.
- Every worker-controlled channel is read defensively: the feed counter refuses
  symlinks and skips a file over 64 MiB instead of walking it, `read_channel`
  refuses a non-regular file before and after the open, parses at most 4 MiB
  per pass, skips (and advances past) a line longer than that instead of
  reporting it forever, and resets a cursor that does not sit on a newline
  boundary, and `objective::read` reads at most 64 KiB from a regular file
  (bytes, then a lossy decode, so a cut inside a multibyte character keeps the
  rest instead of dropping the objective). The dashboard
  must never let a worker-chosen path turn a 2 s pass into an unbounded read.
  `inbox::append_line_path` also refuses a symlinked parent or grandparent
  under a worker's `sandbox/` tree: a worker could otherwise point
  `<dir>/sandbox` at another worker's channel. Host-owned paths are not
  checked, so relocating `.mx` with a symlink still works.
  A cursor is an offset into an append-only file: a rewrite that keeps the
  same length cannot be told apart and is out of contract.
- The dashboard header appends the orchestrator name after its width
  accounting, so it is sanitized explicitly; every other row goes through
  `Line::push_data`. `wrap` measures indentation in characters, not bytes: a
  U+3000 indent was swallowing the first words of a task line.

## Text, slugs, records

- `util::slugify` is ASCII-only (`日本語` becomes `agent`), so worker and tmux names must
  stay Latin; filename and session-name derivation both rely on it.
- Anything rendered from a record or config passes through
  `util::sanitize_terminal_text` / `display_safe`; `clip` and `display_width` share one
  cluster walk (emoji, ZWJ, flags).
- Placeholders: `{name} {task} {dir} {root} {session} {orchestrator} {parent} {brief}
  {prime_session_file} {prime_session_id} {home} {uid} {runtime} {objective} {model}`.
  `{model}` is expanded only in `model_args`; elsewhere it stays literal so a task
  text cannot leak it. `{uid}` and `{runtime}` exist for sandbox profiles
  (`{runtime}` is `XDG_RUNTIME_DIR`, so a profile can mask the sockets there), and
  `{objective}` is the shared objective slug, empty for a worker that belongs to no
  objective. Expansion is single-pass, and unknown placeholders stay literal.
- OMP receives the brief only through MX_BRIEF (`brief_args` stays `[]`; the legacy
  vector is auto-cleared at load).
- Editing `tools/mx-omp.ts` changes the extension fingerprint and refreshes installed
  copies on spawn; keep the `__MX_BIN__` first-occurrence replacement semantics.

## Free-pi and Freebuff

- free-pi parses its own argv before Pi's parser runs and exits 2 on anything it
  does not document: `-e`, `--append-system-prompt`, `--session-dir` and a
  positional prompt are all "unknown argument". Never add Pi flags to the
  `freepi` harness; the launch carries none.
- free-pi reads `.pi/mcp.json` only after the folder is trusted
  (`~/.free-pi/agent/trust.json`, a boolean per canonical path). A worker inside
  tmux cannot answer that prompt, so the driver writes the entry at spawn. That
  file is machine state: never commit it, and do not expect `mx install freepi`
  to leave the project self-contained.
- freebuff's positional argument accepts only `login` and `doctor`, so the task
  is typed into its TUI. `--trust-agents` is what skips its `.agents`/`mcp.json`
  trust question; without it a worker sits on the prompt.
- freebuff reads project servers from `.agents/mcp.json` and its schema is a
  strict object: `type`, `command`, `args`, `env`. An extra `cwd` or `timeout`
  makes the file invalid, and the whole file is then skipped with only a debug
  line.
- Both harnesses get the task through `send_text` after the pane paints. The
  wait is bounded (15 s) and not a readiness signal: if the harness opens a
  consent, login or "resume?" prompt, the typed text lands there instead. Check
  `mx worker capture NAME` and the `login` rows of `mx doctor` first.
- free-pi is typed **one line**, never a bracketed paste: after a paste start
  its editor buffers every key, including Enter, until it sees the end marker,
  and the paste tmux sends here never delivers one. The prompt stays in the
  composer forever. `multiline_keys()` is false for it for this reason.
- free-pi also **drops the first Enter** it receives after painting its TUI (it
  relaunches itself, and input reaching the previous process goes nowhere), so
  the task sat parked through one Enter and even two. `submit_presses()` is 10
  with a 1.1 s gap, which covers the ~7 s observed before a turn starts; every
  press after a successful submit is a no-op because the editor discards an
  unbound control character and an empty composer ignores Enter. This is why a
  `freepi` spawn takes ~12 s and a `freebuff` one ~5 s. mx also turns tmux's
  `extended-keys` on for the pane (best effort: older tmux rejects it) because
  free-pi warns that modified Enter keys are lost otherwise. If the task is
  still on the input line after the whole burst, mx logs a warning and retypes
  it once: that is the recovery an operator used to apply by hand with
  `mx worker send NAME "..."`.
- Do not try to detect the submit from the pane: free-pi rotates an ad box and a
  credit counter, so the screen changes on its own and a "the pane moved"
  signal fires while the prompt is still parked.
- `npx -y free-pi-cli@latest` resolves and may self-update on every spawn: the
  worker's launch is network-dependent, unlike the other built-ins.

## fx and Jcode

- fx reads MCP servers from `~/.fx/mcp.json` (`$FX_HOME/mcp.json` when set) and
  from a project `.mcp.json` only after an interactive approval recorded in
  `~/.fx/settings.json`; the global file wins a name collision. The driver
  therefore writes the `mx` entry to the user-level file, and `mx install fx`
  does the same, so a plain `fx` session needs no prompt.
- fx gives a stdio MCP child a **minimal** environment: HOME, LOGNAME, PATH,
  PWD, TERM, USER. `MX_AGENT` and friends do not arrive that way. fx's loader
  expands `${VAR}` and `${VAR:-default}` in an `env` value from the fx process's
  own environment (the worker's), so the entry references `${MX_AGENT:-}`,
  `${MX_PARENT:-}`, `${MX_PROJECT:-}` and `${MX_TMUX_SOCKET:-}`. A bare
  `${VAR}` with no default makes fx reject the whole server when the variable
  is unset. `${VAR}` in `args` is passed literally.
- `fx "<prompt>"` starts the TUI with a first prompt, so fx keeps the task in
  argv. `fx -c/--resume` continues the remembered **workspace** session, which
  every worker in one project shares; `resume_args` stays empty and a restart
  launches a fresh session and re-sends the task.
- `fx models` prints a header plus ` - name` lines, which the line reader
  cannot use; `mx models fx` runs `fx models --json` and collects the `ids`
  array through `models_json_key`.
- jcode has no positional prompt: the slot is a subcommand, and `jcode run`
  exits after one answer. Its task is typed into the TUI like free-pi's.
- jcode's default daemon (`jcode serve`) owns MCP servers, so its children
  inherit the environment of whichever client started the daemon. The spawn
  passes `--socket .mx/jcode/<session>.sock`, giving each worker a
  daemon started with that worker's MX_AGENT. The daemon outlives the pane, so a
  restart dials the same socket.
- `jcode --resume` without an id lists sessions instead of resuming, and session
  ids are not stable across spawns. `resume_args` stays empty; a restart starts
  a fresh client and types the task again.
- jcode reads project instructions from `AGENTS.md` and servers from
  `.jcode/mcp.json` (global: `~/.jcode/mcp.json`). `jcode doctor` is the fastest
  environment probe; `mx doctor` checks `~/.jcode/auth.json` for the login row.

## Prime Agent

- mx persists `prime_session_file` / `prime_session_id`, resolves `activeSessionId` from the
  daemon on demand, and never writes it to disk. It never calls `prime-agent shutdown`
  and never deletes a transcript.
- For Prime, `list`, `status` refreshes and `wait` follow the daemon rather than the pane:
  an idle `wait` finishes after six seconds of stable daemon state.
- If the session file is gone, restart or restore starts a fresh Prime session and
  clears the stale identity.
