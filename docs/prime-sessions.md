# Prime Agent sessions: reference and implications for `mx`

This note explains how Prime Agent models, persists, and resumes a session, then
maps that model onto `mx`. It records what the installed build and the upstream
sources actually do, the gaps that existed, and how `mx` now handles them. The
implementation described below is in `src/prime.rs`, `src/worker.rs`,
`src/registry.rs`, `src/config.rs` and `src/main.rs`.

Research base: `prime-agent` 0.10.3-beta.17 installed at
`/home/user/.local/share/prime-agent/prime-agent`, the upstream repository
[`PrimeIntellect-ai/prime-agent`](https://github.com/PrimeIntellect-ai/prime-agent)
at `main` (12 November 2026), and probes against an isolated agent directory
under `/tmp/pa-lab-mx`. Every claim marked *probe* was reproduced there; the
commands are summarized in [Verified, unverified, and
version-dependent](#verified-unverified-and-version-dependent).

The upstream repository is the harness documentation today. The Prime
Intellect documentation site covers training, inference, and the platform API;
`https://docs.primeintellect.ai/prime-agent` returns 404, as do the
`prime-agent` paths on `primeintellect.ai` and `app.primeintellect.ai`. The harness's own
documentation is `README.md` and the per-crate `README.md` files in the
repository, especially `crates/pa-daemon/README.md` (session supervision) and
`crates/pa-cli/README.md` (CLI and daemon client).

## The mental model

Prime Agent has four nested concepts. `mx` now records the two durable ones and
resolves the routing one on demand:

- **Session file**: one append-only JSONL transcript, named by a UUID v7. It
  holds the conversation tree, model changes, compaction entries, goals, and the
  session state marker. It is the durable identity.
- **Session**: the logical conversation. It may be resident (a worker process
  is hosting it), idle, or archived. The same session can be resumed many times,
  in different clients and processes, without changing its session id.
- **Active session id**: the routing id of one resident worker AKA the
  "activity" id. It is not stable across a stop/resume cycle. `mx` must not
  persist it as the session identity.
- **Worker**: the supervised process that hosts one session's engine (and its
  Python kernel, queues, subagents). One worker process per active session.
  Workers are children of the daemon supervisor, not of the CLI that started
  them.

`mx` adds a fifth: a **tmux session**. A tmux session is a terminal host. It
owns a pane, a cwd, an environment, and a shell. On Prime, it does not own the
conversation: the TUI is a client of the daemon, and the daemon keeps the
worker alive when that client exits.

```text
mx worker record ──prime_session_file/id──▶ session file (durable identity)
       │                                           ▲
       └──session──▶ tmux pane ──client──▶ daemon ─┘
                                         │
                                    activeSessionId (resolved per action)
```

The upstream `interactive_mode.rs` says it plainly: "resolve the daemon socket,
ensure a supervisor is listening, pick the session from the CLI session flags,
and hand off to the pa-tui interactive loop; the session keeps running in the
worker after exit"
([`crates/pa-cli/src/interactive_mode.rs:1-3`](https://github.com/PrimeIntellect-ai/prime-agent/blob/main/crates/pa-cli/src/interactive_mode.rs#L1-L3)).

## Example

The excerpt below was produced by the probe. The session was created in a tmux
pane, the pane was killed, then the session was resumed and finally woken by
`prime-agent send`. Lines are shortened and the comments are annotations, not
file content.

```text
<agent-dir>/sessions/01a1d1a4-bf7b-76ac-beb0-05463bc29971.jsonl
{"type":"session","version":3,"id":"01a1d1a4-bf7b-76ac-beb0-05463bc29971",
 "timestamp":"2026-11-12T21:23:17.499Z","cwd":"/tmp/pa-lab-mx/proj","rlmDepth":0}
{"type":"model_change",...,"provider":"amazon-bedrock","modelId":"amazon.nova-2-lite-v1:0"}
{"type":"session_state",...,"state":{"status":"active"}}
{"type":"session_state",...,"state":{"status":"archived"}}   # after stop
{"type":"session_state",...,"state":{"status":"active"}}     # after wake
{"type":"custom_message","customType":"agent_message",...}    # send delivery
```

The session id stays `01a1d1a4-bf7b-76ac-beb0-05463bc29971` throughout. The
active session id changed from `2b58942af92d` to `35605091fe0f` across the stop
and wake, while the worker pid changed from `1995419` to `1997428`. This is the
single most important fact for an external orchestrator: address the session
file, not the active id.

The two ids are intentionally different namespaces. `sessionId` is the transcript
identity and the one a `--resume` selector or a saved-session wake resolves.
`activeSessionId` names the current resident worker; a `kill`, a `stop`, or a
daemon restart invalidates it. `mx` therefore persists only `prime_session_file`
and `prime_session_id` and resolves `activeSessionId` from the daemon when it
needs to route a `stop`.

## Identity at launch

There are three usable channels, in increasing order of directness.

1. **The session file.** An interactive `prime-agent --resume <path|id>`
   resolves a saved session and creates a worker over its file. The file name is
   `<uuid>.jsonl` under `<agent-dir>/sessions/` (or
   `$PRIME_AGENT_SESSION_DIR`). The header carries `id`, `version: 3`, `cwd`,
   and optional `parentSession`/`rlmDepth`/`git`. The CLI also accepts a
   session-id prefix or a session name, resolved by
   `pa_core::session::discovery::resolve_session_path`.
2. **The daemon list.** `prime-agent sessions --json` returns, per resident
   row, both `sessionId` (durable) and `activeSessionId` (resident routing id),
   plus `sessionFile`, `workerPid`, `attachedClients`, `lifecycle`, `activity`,
   and `isStreaming`. `prime-agent list --all --json` includes saved and
   archived rows, with `firstMessage` and usage.
3. **The daemon protocol.** A client can send `create` with an explicit
   `sessionPath`, `continueRecent`, or `noSession`, plus `lifecycle:
   "resident"|"client_owned"`. `attach`/`reattach` take an
   `activeSessionId`; `kill` takes an `activeSessionId`; `prompt` and
   `send_message` route by an active id or a saved-session selector. The
   protocol types are in
   [`crates/pa-types/src/daemon/command.rs`](https://github.com/PrimeIntellect-ai/prime-agent/blob/main/crates/pa-types/src/daemon/command.rs).

There is no `--session-id` or `--create-session-id` flag on the interactive
CLI, and no documented way for `mx` to name a session at launch. `mx` has to
learn the id after launch or create the file through the daemon protocol.

### Lifecycle values are three different axes

The list row mixes fields that are easy to conflate:

| Field | Values observed | Meaning |
| --- | --- | --- |
| `lifecycle` | `live`, `archived`, `draft` | residency/catalog state: a resident worker, a saved-and-stopped session, or a draft that has not had a turn |
| `activity` | `working`, `idle` | turn activity of the resident worker |
| `workerState` | `ready`, `recovering` | whether the worker can accept commands |
| `isStreaming` | boolean | a provider stream is in flight |
| `attachedClients` | number | interactive clients attached to the worker |

After a pane is destroyed, the probe showed `attachedClients: 0` while
`lifecycle` stayed `live` and `workerPid` stayed the same. After `prime-agent
stop`, the row left `sessions --json` entirely; `list --all --json` still found
it with `lifecycle: archived`. `prime-agent send` to that stopped session
recreated a worker over the same file and returned `deliveryStatus: delivered`,
with a new `activeSessionId`.

## Lifecycle surfaces

| Surface | Creates | Resumes | Branches | Stops / hides | Identifies itself |
| --- | --- | --- | --- | --- | --- |
| Interactive `prime-agent` | yes (daemon worker) | `--resume [path\|id]`, `--continue`, `agents` | `--fork <path\|id>` | `/quit` detaches; the worker stays | TUI; `sessions` |
| `prime-agent --print` / `--mode json` | in-process, daemonless | `--resume` reopens the file | `--fork` | process exit | session header |
| `prime-agent send` | no | wakes a saved session | no | no | `agentmsg_…` id plus target ids |
| `prime-agent stop` | no | no | no | kills the worker, writes `archived` | active id |
| `prime-agent attach` | no | attaches the TUI | no | detach | active id |
| `prime-agent shutdown` | no | no | no | stops every worker and the daemon | daemon socket |
| `prime-agent doctor [--fix]` | no | no | no | reaps stale sockets/orphans | discovery |
| `prime-agent incident` | no | no | no | read-only log timeline | session id filter |
| Daemon protocol | `create` | `attach`/`reattach` | `fork` | `kill`, `complete_owned_session` | wire ids |

The `--print`/`json` path is daemonless and different: it hosts the engine in
the CLI process, runs subagents in-process, and disposes its kernels on exit.
It is the right surface for short machine-driven turns, not for a session that
must survive. The daemon path is the one `mx` uses when it launches the TUI.

### The daemon is not owned by the pane

`ensure_daemon_running` connects to the socket, and when absent spawns
`prime-agent --mode daemon --daemon-socket <path>` detached with `setsid`, so
the supervisor does not share the TUI's terminal session
([`crates/pa-cli/src/interactive_mode/daemon.rs:96-160`](https://github.com/PrimeIntellect-ai/prime-agent/blob/main/crates/pa-cli/src/interactive_mode/daemon.rs#L96-L160)).
The supervisor then spawns one worker per active session.

The observed result is the important one for `mx`:

```text
$ tmux kill-session -t pa-client          # the only client pane
$ prime-agent status --json
... "sessionCount": 1, "hasTrackedWorkers": true
$ prime-agent sessions --json
... "attachedClients": 0, "workerPid": 1995419, "lifecycle": "live"
$ ps -ef | grep pa-lab-mx
prime-agent --mode daemon --daemon-socket /tmp/pa-lab-mx/daemon.sock
prime-agent worker
```

Killing the tmux session does not stop the turn, the Python kernel, the
subagents, the schedules, or the session. It only detaches the client.

## Resume and wake semantics

`--resume <selector>` resolves a saved session. A path-like selector is used as
a path; otherwise an exact name match wins, then a session-id prefix or suffix,
with `Ambiguous` on a tie and `NotFound` plus a suggestion on a miss. The
resolution code is
[`crates/pa-core/src/session/discovery.rs`](https://github.com/PrimeIntellect-ai/prime-agent/blob/main/crates/pa-core/src/session/discovery.rs).

On the daemon, a resume is a `create` with `sessionPath`. If a worker already
hosts the file, the supervisor reuses it instead of launching a second worker
([`crates/pa-daemon/src/supervisor/sessions.rs:629-683`](https://github.com/PrimeIntellect-ai/prime-agent/blob/main/crates/pa-daemon/src/supervisor/sessions.rs#L629-L683)).
If the session is stopped, a new worker opens the same file, acquires its
lease, repairs a truncated tail if needed, and appends only new rows. The lease
is the uniqueness guard: one process per canonical session file, with stale
owners reclaimed
([`crates/pa-daemon/src/lease.rs:1-30`](https://github.com/PrimeIntellect-ai/prime-agent/blob/main/crates/pa-daemon/src/lease.rs#L1-L30)).

`prime-agent send [--from <agent>] <agent> <message>` is the small wake primitive. It resolves
the target in the saved-session catalog when no resident exists, starts a
worker over that file, delivers the message, and returns the delivery result.
The probe showed `deliveryStatus: delivered` and a new `activeSessionId`. This
is the cheapest way for `mx` to re-enter a session without attaching a TUI.

`--continue` has a different meaning in the interactive path: it opens the
agents view with the newest session for the cwd preselected, so a human
confirms what to continue. In the headless path it reopens the newest session
for the cwd directly. An orchestrator should use `--resume <id>`; `--continue`
either opens a picker or depends on the cwd's most recent file.

`--fork` creates a new file whose header's `parentSession` points at the source.
It does not continue the original. The upstream fork code copies the root-to-leaf
path and re-emits labels; git state rows are removed because they describe the
source repository. The probe did not fork a live session.

### What happens on stop, crash, and reboot

| Event | Worker | Session file | Resume possible | `mx` behavior |
| --- | --- | --- | --- | --- |
| TUI exits or pane dies | stays | unchanged | yes, and the worker is still resident | marks the worker `exited` |
| `prime-agent stop` | killed | `session_state: archived` | yes, wakes over the same file | invoked by `kill` before the pane is closed |
| daemon `shutdown` | stopped | idle workers are not revived; the observed log says "reopens on the next client open" | yes, by resume or send | never invoked by mx |
| supervisor crash | workers re-register with backoff | intact | yes | `mx restore` cannot see them |
| machine reboot | gone | intact | yes, on first open | fresh harness process |
| `mx worker kill` | stopped if resident | intact | yes, wakes over the same file | stops the active id, then closes the pane |
| `mx worker kill --forget` | stopped if resident | intact | yes, wakes over the same file | stops, closes the pane, deletes the record |

The archived state is written both by a graceful stop and by the supervisor's
post-kill belt
([`crates/pa-daemon/src/stop_cleanup.rs:122-169`](https://github.com/PrimeIntellect-ai/prime-agent/blob/main/crates/pa-daemon/src/stop_cleanup.rs#L122-L169)).
It cancels the scheduled jobs of the session tree. It is a state marker in the
file, not a move to another directory. The legacy `sessions-archive/` directory
is read-only product history: saved-session wake lazily restores a file from it
without overwriting a live path, and "no new sessions are physically archived"
([`crates/pa-daemon/README.md:34-42`](https://github.com/PrimeIntellect-ai/prime-agent/blob/main/crates/pa-daemon/README.md#L34-L42)).

## What is persisted, and where

The layout root is `$PRIME_AGENT_CODING_AGENT_DIR` (fallback `~/.prime/agent`).
`$PRIME_AGENT_SESSION_DIR` moves only the sessions root.

| Path | Role |
| --- | --- |
| `<agent-dir>/sessions/<uuid>.jsonl` | durable transcript, JSONL v3 |
| `<agent-dir>/sessions/<uuid>.info-cache.json` | resumable scan sidecar, versioned; a mismatch forces a cold scan |
| `<agent-dir>/sessions/<uuid>.window-cache.json` | disposable certified window; invalidated by file generation |
| `<agent-dir>/session-artifacts/<root-id>/` | per-session artifacts, including `scheduled-jobs.json` and RLM child trees |
| `<agent-dir>/session-artifacts/<root-id>/<child-id>/<child-id>.jsonl` | RLM child transcript |
| `<agent-dir>/session-leases/<sha256(path)>.lock/owner.json` | one-writer lease with pid and process start id |
| `<agent-dir>/rlm-ledger/<sha256(sessions-dir)[:16]>.jsonl` | daemon-owned spawn/rename/delete ledger for subagent topology |
| `<agent-dir>/logs/daemon.sock.<hash>.log` | supervisor log, read by `incident` |

The transcript v3 header and entry types are in
[`crates/pa-types/src/session.rs`](https://github.com/PrimeIntellect-ai/prime-agent/blob/main/crates/pa-types/src/session.rs).
Unknown entry types are preserved verbatim; unreadable lines are skipped on load.
The current version is 3; v1 and v2 are migrated on open. `session_state`
carries `active`/`archived`/`crash`, `session_info` carries the display name,
and `compaction` carries `summary`, `firstKeptEntryId`, and `tokensBefore`.

Subagent topology does not live in the session files. It is read from the RLM
ledger, so passivated children remain visible to `list --all` and the saved
session catalog. A child is addressed by name, RLM child id, or persisted
session id. `rlm.spawn` and `rlm.create_session` create real daemon sessions,
one supervised worker per child; depth defaults to 2. A killed parent closes
its resident children with it, except across `SIGKILL`.

## What `mx` does now

The implementation has five parts:

- **Registry identity.** A `Worker` has optional `prime_session_file: PathBuf`
  and `prime_session_id: String`. Both are `null` for other harnesses and for
  older records that predate the fields. `activeSessionId` is not a record
  field. `mx worker list --json` exposes the two durable fields.
- **Discovery.** After creating the pane and saving the record, `spawn` polls
  `prime-agent sessions --json` every 250 ms for at most ten seconds. It matches
  the worker's canonical cwd, the creation window, and excludes ids already
  claimed by another mx worker. One candidate is recorded; zero candidates lead
  to a warning and a passive retry on a later status refresh; two or more stay
  ambiguous rather than guessing.
- **Resume.** The built-in `prime` harness has
  `resume_args = ["--resume", "{prime_session_file}"]`. `restart` detaches the
  old pane (the daemon worker is untouched) and starts the harness with the
  resume arguments in place of the task. `restore` does the same after a reboot,
  parents before children. `args`, the brief and MCP arguments remain. If the
  transcript no longer exists, mx starts a fresh session and drops the stale
  identity.
- **Stop.** `kill` loads one fresh roster snapshot for the whole subtree and,
  deepest first, calls `prime-agent stop <activeSessionId>` for each resident
  Prime worker before killing its pane. No resident row means no stop call.
  A failed `stop` keeps both pane and record and returns the CLI error.
  `kill --forget` follows the same path, then removes the record; it never
  deletes the transcript.
- **Status and wait.** `refresh_statuses` makes one cached roster call (two
  seconds) shared by all Prime workers. `activity: working` or `isStreaming`
  maps to `running`; a resident idle row maps to `waiting`; `lifecycle:
  archived` or `crash` maps to `paused`; a saved row with no pane maps to
  `exited`. A resident worker with no attached client stays `running` after its
  pane disappears. `wait` follows the same mapping: a working session stays
  pending, an idle or archived one settles after six stable seconds.

The daemon is the user's. mx neither starts an isolated daemon nor calls
`prime-agent shutdown`, and the roster commands are read-only. If either roster
command fails, status falls back to tmux and the CLI emits one warning per
process instead of freezing `mx`.

`send`, `doctor`, the dashboard layout and MCP wiring are deliberately outside
this change. In particular, `mx worker send` still types into a live pane; a
stopped Prime session is not woken by that command.

### One daemon, many identities

By default all Prime workers on a machine share the user-level agent directory
and the default daemon socket. Two `mx` workers in different projects therefore
report through the same daemon; the `cwd` in a session row distinguishes them,
but the tmux session name does not. `mx` starts every Prime worker with no
`PRIME_AGENT_DAEMON_SOCKET`, no `PRIME_AGENT_SESSION_DIR`, and no per-worker
agent directory. Discovery and status use the same daemon settings as the
launched TUI, so the `command` must resolve to the same `prime-agent` binary and
environment.

This is a design choice, not a bug: the daemon's session catalog is meant to
span projects, and `prime-agent agents` is the cross-project view. But it has
three consequences for `mx`:

1. `mx doctor` cannot claim a Prime worker is isolated from its siblings; they
   share a daemon and a credential store.
2. `prime-agent shutdown` is global to the socket. It stops workers created by
   every `mx` project using that socket. `mx` must not call it as a per-worker
   cleanup.
3. A per-worker isolated daemon is possible with `--daemon-socket` (or
   `PRIME_AGENT_DAEMON_SOCKET`), but then `mx` owns the lifecycle of that
   daemon too. If `mx` uses isolation, it needs a daemon per project or per
   worker, plus a sweep on `kill --forget`. The probe used an isolated socket
   to avoid touching existing sessions, and it worked with a dedicated agent
   dir and sessions dir.

## Decisions and limits

- **Daemon policy.** mx uses the user's shared daemon. It does not create a
  daemon per project or per worker, and it never stops the daemon globally.
- **Routing id.** `activeSessionId` is resolved on demand. A resident row's id
  is used for `stop`; a saved row's possibly stale id is ignored.
- **Naming.** The transcript file and `sessionId` remain the identity.
  `prime-agent rename` is a display convenience and is not mirrored into the mx
  record.
- **Cleanup.** `kill` clearly stops only the resident worker hosting the
  session. `--forget` deletes the mx record, never the JSONL transcript. Removing
  the transcript remains a manual action; `session-artifacts/` may still hold a
  useful subagent tree.
- **Aliases.** Automatic discovery applies to the built-in harness named
  `prime`. A custom harness with another name and `command = "prime-agent"`
  must set `resume_args` itself; it is not treated as the built-in Prime
  integration.
- **Discovery limits.** A session whose `created` timestamp is absent or more
  than 60 seconds after the worker record cannot be associated at spawn. It
  stays without identity, with a warning, and is retried on refresh. Two
  matching sessions are never resolved by guessing.
- **Status failure.** If either roster command fails, tmux status is preserved
  and the CLI emits one warning. The command timeout is two seconds, so a stuck
  daemon client cannot freeze the dashboard.
- **Not in this change.** `send` still requires a live pane and types into it;
  `doctor` does not report Prime daemon health; the TUI does not add a separate
  Prime panel; MCP tools are unchanged.

## Acceptance test for `mx`

The automated suite uses a fake `prime-agent` in `PATH`, records every call and
serves JSON fixtures. It covers spawn discovery, `restart` with `--resume`,
`restore` with a missing transcript, `kill`/`stop`, a failing `stop`, status
mapping and `wait`. The manual sequence below exercises the same paths against
an isolated real daemon. Use an isolated agent dir and socket so it cannot touch
your sessions.

```sh
lab=$(mktemp -d)
mkdir -p "$lab/agent" "$lab/sessions" "$lab/proj"
export PRIME_AGENT_CODING_AGENT_DIR="$lab/agent"
export PRIME_AGENT_SESSION_DIR="$lab/sessions"
export PRIME_AGENT_DAEMON_SOCKET="$lab/daemon.sock"

# 1. Launch a TUI in a pane (harness=prime), record the session file.
# 2. Kill the pane; assert the worker survives and attachedClients drops to 0.
prime-agent sessions --json | jq '.sessions[] | {sessionId, sessionFile, workerPid, attachedClients}'

# 3. Resume with the recorded file; assert the same sessionId and a reused worker.
prime-agent --resume "$lab/sessions/<uuid>.jsonl"
prime-agent sessions --json | jq '.sessions[] | {sessionId, workerPid, attachedClients}'

# 4. Stop; assert list --all shows lifecycle=archived.
prime-agent stop <active-session-id>
prime-agent list --all --json | jq '.sessions[] | {sessionId, lifecycle}'

# 5. Send; assert the same sessionId wakes with a new activeSessionId.
prime-agent send <session-id> 'Reply OK' --json
prime-agent sessions --json | jq '.sessions[] | {sessionId, activeSessionId, workerPid}'
```

The mx-specific assertions are that `list --json` exposes
`prime_session_file`/`prime_session_id`, pane death does not turn a working
Prime session into `exited`, `restart` passes the recorded file to `--resume`,
and `kill` stops the active id before removing the pane. `send` is intentionally
not part of this acceptance test; it remains pane-bound.

## Verified, unverified, and version-dependent

### Verified by probe

Environment: `prime-agent` 0.10.3-beta.17, isolated
`PRIME_AGENT_CODING_AGENT_DIR=/tmp/pa-lab-mx/agent`,
`PRIME_AGENT_SESSION_DIR=/tmp/pa-lab-mx/sessions`,
`PRIME_AGENT_DAEMON_SOCKET=/tmp/pa-lab-mx/daemon.sock`, a private tmux socket,
and the upstream `PRIME_AGENT_FAUX_SCRIPT` seam for the daemonless headless
smoke test. The interactive TUI itself used the installation's default model
because the isolated faux model is not available to the daemon's model
resolution; this is why the TUI rows show the `amazon-bedrock` fallback.

| Claim | Evidence |
| --- | --- |
| Killing the client pane leaves the daemon and worker alive | `tmux kill-session`; `status --json` still reported `sessionCount: 1`; `sessions --json` kept `workerPid: 1995419` and set `attachedClients: 0` |
| Resume on a detached session reuses the worker | `--resume <uuid>`; same `workerPid`, `attachedClients: 1`, same `sessionId` |
| `stop` kills the worker and removes it from `sessions` | `prime-agent stop 2b58942af92d --json` returned `command: kill, success: true`; the next `sessions --json` was empty |
| `stop` writes an archived state | `list --all --json` showed `lifecycle: archived` for the same `sessionFile`; the JSONL gained `session_state: archived` |
| `send` wakes a stopped session over the same file | `send <session-id>` returned `deliveryStatus: delivered`; a new `activeSessionId` appeared with the same `sessionFile` and a new `workerPid` |
| The active id is not stable across a wake | before stop `2b58942af92d`, after wake `35605091fe0f`, same `sessionId` `01a1d1a4-bf7b-…` |
| `session --json` exposes both ids | each resident row carries `activeSessionId` and `sessionId` plus `sessionFile` |
| A headless `--print` run persists a session file | with `PRIME_AGENT_FAUX_SCRIPT`, `Say LAB-OK` printed `LAB-OK` and left a v3 JSONL plus an info-cache sidecar |
| The CLI accepts a custom socket and agent dir | `status --json` reported the isolated socket and a fresh supervisor pid |
| `session export` exists | help lists `session export <file> [output]` |

### Documented but not re-probed here

- `prime-agent attach <agent>` against an already-detached worker. The probe
  used `--resume`; `attach` takes an active id and was not exercised.
- `prime-agent --fork <path|id>` producing a child file. The upstream
  `fork_from`/`branch_navigation` code describes the copy, but the probe did not
  fork a live session.
- `client_owned` lifecycle cleanup. It is present in the protocol enum; the
  probe used the default resident path.
- Automatic idle passivation (`idleEvictionMinutes`, default 90 in the observed
  daemon log). It stops idle workers; a stopped worker is still resumable.
- Supervisor restart while a worker has a running turn. The upstream README
  documents worker re-registration and roster rebuild, not a busy-turn probe.
- Compaction, goal, heartbeat, and scheduled-job behavior after a wake. The
  `stop` path cancels scheduled jobs; the wake path reopens the file.
- Windows and macOS. Everything here was measured on Linux.

### Version-dependent

- The daemon protocol is versioned: the probe reported `protocolVersion: 7`
  and `schemaId: protocol-7-schema-30-…`. A client that speaks the wire
  directly must negotiate this handshake; the CLI hides it.
- The `sessions --json` field set is not a stability contract in the usual
  sense, but it is what the installed CLI prints. Treat absent fields as
  unknown, and do not assume `activeSessionId` is present on saved rows.
- The `sessions` root can move through `PRIME_AGENT_SESSION_DIR`; the agent root
  through `PRIME_AGENT_CODING_AGENT_DIR`; the socket through
  `PRIME_AGENT_DAEMON_SOCKET` or `--daemon-socket`. The socket precedence is
  flag, then env, then the per-user default, as the `pa-cli` source config
  documents.
- `PRIME_AGENT_FAUX_SCRIPT` is a verification seam, not a product feature. Use
  it only in isolated tests.

## Sources

- Repository: <https://github.com/PrimeIntellect-ai/prime-agent>
- Harness README (daemon continuity, commands, long-running work):
  <https://github.com/PrimeIntellect-ai/prime-agent/blob/main/README.md>
- `pa-daemon` README (supervisor, workers, roster, saved-session wake, leases,
  RLM ledger):
  <https://github.com/PrimeIntellect-ai/prime-agent/blob/main/crates/pa-daemon/README.md>
- `pa-cli` README (modes, daemon client, discovery, update flow):
  <https://github.com/PrimeIntellect-ai/prime-agent/blob/main/crates/pa-cli/README.md>
- `pa-core` README (session engine, persistence, RLM host):
  <https://github.com/PrimeIntellect-ai/prime-agent/blob/main/crates/pa-core/README.md>
- Interactive wiring and daemon ensure:
  <https://github.com/PrimeIntellect-ai/prime-agent/blob/main/crates/pa-cli/src/interactive_mode.rs>
- Daemon protocol command types:
  <https://github.com/PrimeIntellect-ai/prime-agent/blob/main/crates/pa-types/src/daemon/command.rs>
- Session file types:
  <https://github.com/PrimeIntellect-ai/prime-agent/blob/main/crates/pa-types/src/session.rs>
- Session leases:
  <https://github.com/PrimeIntellect-ai/prime-agent/blob/main/crates/pa-daemon/src/lease.rs>
- Saved-session catalog and wake:
  <https://github.com/PrimeIntellect-ai/prime-agent/blob/main/crates/pa-daemon/src/session_catalog.rs>
- Stop cleanup and archived state:
  <https://github.com/PrimeIntellect-ai/prime-agent/blob/main/crates/pa-daemon/src/stop_cleanup.rs>
- RLM ledger:
  <https://github.com/PrimeIntellect-ai/prime-agent/blob/main/crates/pa-daemon/src/rlm_ledger.rs>
- RLM children:
  <https://github.com/PrimeIntellect-ai/prime-agent/blob/main/crates/pa-daemon/src/rlm_children.rs>
- Prime Intellect documentation site (platform, not the harness):
  <https://docs.primeintellect.ai>

## Further reading for a deeper integration

The current implementation relies on the CLI JSON. A future daemon client or
Prime-aware `send` would start with these upstream files:

1. `crates/pa-daemon/src/supervisor/sessions.rs` (`handle_create`,
   `reuse_live_worker_for_create`, `handle_list`) for the exact reuse rules.
2. `crates/pa-daemon/src/worker/create.rs` for the resume/lease/tail-repair
   sequence and the creation prefix.
3. `crates/pa-daemon/src/session_catalog.rs` plus `session_store.rs` for the
   saved-session selector semantics (prefix vs name, cwd scope, ambiguity).
4. `crates/pa-daemon/src/stop_cleanup.rs` for what `kill`/`stop` archives and
   cancels.
5. `crates/pa-types/src/daemon/command.rs` if `mx` needs a direct socket client;
   the CLI JSON is enough for the current behavior.

Everything else in the repository is either an implementation detail of the
agent loop or unrelated platform documentation. Reading the whole tree would
not change the integration decisions above.
