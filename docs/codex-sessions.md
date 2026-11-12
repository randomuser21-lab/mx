# Codex sessions: reference and implications for `mx`

This note explains how Codex models, persists, and resumes a session, then maps
that model onto `mx`. It is a reference plus integration analysis: it records
what the Codex surfaces actually do, what `mx` currently assumes, and which gap
is worth closing first. It proposes direction, not a patch.

Research base: the official Codex documentation at
`learn.chatgpt.com/docs` (October-November 2026), the installed
`codex-cli 0.167.2`, and probes against the installed binary with an isolated
`CODEX_HOME`. Every claim marked *probe* was reproduced; the commands are
summarized in
[Verified, unverified, and version-dependent](#verified-unverified-and-version-dependent).

## The mental model

Codex has three nested concepts, and only one of them is what `mx` currently
tracks.

- **Thread**: one conversation. It has an ID, a working directory, a model, a
  name, and a persisted rollout (a JSONL transcript). A thread survives the
  process that created it.
- **Turn**: one user request plus the agent work that follows. A thread holds
  many turns.
- **Item**: a unit inside a turn, such as a user message, an agent message, a
  command run, a file change, or an MCP tool call.

The app-server docs also define `thread.sessionId`, which is the root of a live
session tree; a forked thread keeps the `sessionId` of the root it came from.
Clients are told to read it from `thread.sessionId` rather than deriving it
from the thread ID. For `mx`, the practical identifier is still the thread ID:
that is what `resume`, `fork`, `archive`, and `queue` accept.

`mx` tracks a fourth thing: a **tmux session**. A tmux session is a process
host, not a conversation. It owns a pane, a cwd, an environment, and a shell.
Those two identities coincide only while the harness process lives. When the
pane dies, the tmux session is gone while the Codex thread remains on disk, and
vice versa: a thread can be resumed in a different pane, or in several panes
over time.

```text
mx worker record ──session──▶ tmux session ──process──▶ codex TUI
       │                                                   │
       └── no field ───────────────────────────────────────┴──thread id──▶ rollout
```

That missing edge is the core finding of this note.

### What is persisted, and where

- **Rollout files** live under `$CODEX_HOME/sessions/YYYY/MM/DD/` as
  `rollout-<timestamp>-<thread-id>.jsonl` (probe). The thread ID appears in the
  filename and again in the `session_meta` record as both `id` and
  `session_id`.
- **Archived rollouts** move to `$CODEX_HOME/archived_sessions/` (probe:
  `codex archive <id>` moved the file and `codex unarchive <id>` moved it back).
- **SQLite state** under `$CODEX_HOME` (`state_5.sqlite`, `thread_history_1.sqlite`,
  and friends) holds a `threads` table with `id`, `name`, `cwd`, `source`,
  `archived`, timestamps, and `first_user_message` (probe). `sqlite_home` in
  `config.toml` moves this runtime state.
- **`session_index.jsonl`** holds `{id, thread_name, updated_at}` entries, but
  it is written by the interactive TUI. A pure `codex exec` run did not create
  it in the isolated home (probe). Do not treat it as the index for all
  sessions.
- **`history.jsonl`** is the interactive prompt/composer history, controlled by
  `history.persistence` (`save-all` or `none`). It is not the thread store.

## Lifecycle surfaces

| Surface | Creates | Resumes | Branches | Hides / deletes | Identifies itself |
| --- | --- | --- | --- | --- | --- |
| Interactive `codex` | yes | `/resume` picker, or `codex resume <id>` | `/fork`, or `codex fork <id>` | `/archive`, `/delete` | TUI picker; `/status`; thread items |
| `codex exec` | yes | `codex exec resume <id>` or `--last` | `codex exec fork <id>` | no | `--json` emits `thread.started.thread_id` |
| `codex resume` | no | yes, interactive TUI | `fork` is separate | no | thread picker |
| `codex fork` | new thread ID | copies stored history | yes | no | prints the new session |
| `codex queue` | no | optional `--resume` | no | no | `--thread <uuid-or-name>` |
| `codex archive` / `unarchive` / `delete` | no | `unarchive` only | no | yes | by UUID or exact name |
| App-server | `thread/start` | `thread/resume` | `thread/fork` | `thread/archive`, `thread/delete` | thread ID in every result and notification |
| Hooks | no | no (observes `source: resume`) | no (observes `source: fork`) | no | `session_id`, `transcript_path` |
| `notify` | no | no | no | no | `agent-turn-complete` payload |

### Identity at launch: the three usable channels

1. **`codex exec --json`**. The first line of the stream is
   `{"type":"thread.started","thread_id":"<uuid>"}` (probe). This is the
   cheapest machine-readable way to learn the ID, but it applies to
   non-interactive runs, and `mx` launches the interactive TUI.
2. **A `SessionStart` hook**. The hook receives `session_id`,
   `transcript_path`, `cwd`, `source` (`startup`, `resume`, `clear`, `compact`,
   `fork`), and `model` (probe; the docs document the same shape). A one-line
   command can append this JSON to a file under `.multiplexeur/`. Important:
   hooks do **not** run unless the hook source is trusted or the launch passes
   `--dangerously-bypass-hook-trust`. In the isolated home, the same command
   wrote nothing until the bypass flag was added; the real `~/.codex/config.toml`
   shows the persisted `[hooks.state]` entry with a `trusted_hash` (probe).
3. **The app-server**. `thread/start` returns
   `{"thread":{"id":"…","sessionId":"…"}}` immediately, before any turn
   (probe). `codex app-server` speaks JSONL on stdio by default, so `mx` could
   own the thread rather than scrape it. This is the clean API path, at the cost
   of replacing the tmux TUI as the session owner or running both.

There is no documented `--thread-id` or `--resume` flag on the interactive TUI
launcher: the install's `codex --help` lists `resume`, `fork`, `queue`,
`archive`, `delete`, and `--remote`, but no flag that says "start the TUI on
this thread". The supported interactive form is the subcommand
`codex resume <id>`, which the CLI reference describes as continuing an
interactive session. I probed the equivalent `codex exec resume <id>`; I did not
drive the interactive TUI here.

### Resume and fork semantics

- `codex resume <id>` continues the **same** thread. In the probe, the resumed
  `exec` run emitted the same `thread_id` as the original.
- `codex fork <id>` copies stored history into a **new** thread ID. In the
  probe, the fork's `thread.started` ID differed, and the new rollout's
  `session_meta` carried `forked_from_id` pointing at the source thread.
- Archiving blocks both. In the probe, `codex exec resume <archived-id>` and
  `codex exec fork <archived-id>` both failed with `session … is archived. Run
  codex unarchive … first.` After `codex unarchive`, fork succeeded. The CLI
  docs describe archive as hiding a session from the picker without deleting
  the transcript; the probe shows it also refuses resume until unarchived.
- Resuming does **not** update `thread.updatedAt` by itself; the timestamp
  moves when a turn starts (docs, app-server thread section). A `mx` health
  check that uses rollout mtime will therefore look stale after a pure resume.
- A resume with a different model provider fails with
  `modelProviderMismatch` (`-32600`) and directs the caller to page history or
  fork instead (docs). `mx` workers can hit this after a provider/config change.
- `tui.resume_cwd` (`current` or `session`) controls which working directory is
  used when the resume cwd differs from the saved one; otherwise Codex asks.
  An explicit `--cd` wins. For `mx`, whose workers have their own `dir`, this
  prompt is a stall risk if the record's directory was moved.
- `codex exec --ephemeral` deliberately does not persist a rollout. A worker
  launched that way can never be resumed later.

### Archive, delete, and reboot are different events

| Event | Rollout on disk | Codex resume possible | What `mx` does today |
| --- | --- | --- | --- |
| tmux pane exits | intact | yes | marks it exited; suggests `restart` |
| `mx worker kill` | intact | yes | closes the pane, keeps the record |
| `mx worker kill --forget` | intact | yes | deletes the record |
| `mx worker restart` | intact | yes, but unused | launches a fresh conversation |
| `mx restore` after reboot | intact | yes, but unused | launches a fresh conversation |
| `codex archive` | moved to `archived_sessions/` | refused until unarchive | invisible to `mx` |
| `codex delete` | removed | impossible | invisible to `mx` |

Archive and delete were confirmed with the CLI and the app-server docs; the
`mx` column is read from the code paths cited above, not from a probe.

The distinction matters because `mx`'s `kill` and `kill --forget` only remove
tmux sessions and records. They leave a resumable Codex thread behind, which is
either a feature (recoverable history) or a leak (unbounded rollout growth),
depending on policy. The current code does not say which.

### Programmatic control: app-server versus CLI

The app-server exposes the full lifecycle as JSON-RPC: `thread/start`,
`thread/resume`, `thread/fork`, `thread/read`, `thread/list`,
`thread/turns/list`, `thread/items/list`, `thread/name/set`, `thread/archive`,
`thread/delete`, `thread/unarchive`, `thread/compact/start`, `thread/revert`,
plus `turn/start`, `turn/steer`, and `turn/interrupt`. Turn progress streams as
notifications. This is what the TypeScript and Python SDKs wrap.

Two practical traps found by probe:

- `thread/list` defaults to **interactive sources only** (`cli`, `vscode`).
  Threads created by `codex exec` did not appear until `sourceKinds: ["exec"]`
  was passed. A `mx` listing built on the default would silently omit every
  non-interactive worker.
- `initialize` must come first on each connection and be followed by an
  `initialized` notification, or every request returns `Not initialized`. My
  first probe hit exactly this, which is a useful warning for any future `mx`
  client.

`codex queue --thread <id> --message …` is the small CLI alternative for
delivering a message to a loaded session, with `--resume` to load it if needed.
It requires a running local daemon or `--remote`, and it accepts text only.

### Hooks and notifications

- `SessionStart` is the only launch-time hook with the ID, and it also fires
  for `resume`, `clear`, `compact`, and `fork` (matcher on `source`).
- `Stop` fires at the end of each turn and also carries `session_id`; `SessionEnd`
  carries the end reason (currently only `other`). In the probe, all three
  fired in order: `SessionStart`, `Stop`, `SessionEnd`.
- `SessionEnd` runs when Codex closes normally, when an open conversation is
  archived/deleted, or after the conversation has been idle for 30 minutes
  with no connected client. It does not fire for subagents (docs). A pane kill
  is therefore not a reliable end signal.
- `notify` runs an external program on `agent-turn-complete`, with a JSON
  payload on argv (`notify = ["python3", "/path/notify.py"]`). This is a
  side channel for turn completion, not session identity.

For `mx`, a `SessionStart` hook is the only way to learn a thread ID from the
interactive TUI while leaving tmux as the process owner. The alternative is
letting the app-server own the thread. The hook requires a trusted entry: Codex
records trust against the hook's current hash, and new or changed hooks are
skipped until reviewed with `/hooks` (docs; the isolated-home probe showed the
same skip). Neither `mx install codex` nor the current hook wiring writes that
trust entry. The bypass flag skips the review, which weakens a safety boundary,
so the trusted-entry route is the one to document. Adding the trust write to
`mx install codex` would be new work, not an existing behavior.

## What `mx` does today

All paths are relative to this repository.

- `src/worker.rs:192-222` builds the harness command, passes MCP args, and
  creates the tmux session. No Codex thread ID is requested or recorded.
- `src/registry.rs:8-25` defines the worker record: `name`, `harness`, `task`,
  `dir`, `session`, timestamps, `status`, `orchestrator`, `parent`, `depth`,
  `socket`. There is no field for a Codex thread, a rollout path, or a provider.
- `src/worker.rs:274-282` (`restart`) kills the tmux session and calls
  `respawn_record`.
- `src/worker.rs:286-327` (`respawn_record`) removes the record and calls
  `spawn` again with the same name, task, directory, parent, and timestamps.
  That launches a **fresh** harness conversation. The old Codex thread is left
  behind, untouched.
- `src/worker.rs:336-355` (`restore`) recreates every worker whose tmux session
  vanished, skipping `done` and `killed`. This is the reboot path, and it has
  the same fresh-conversation behavior.
- `src/config.rs:96-107` defines the built-in `codex` harness with empty
  `args` and a `developer_instructions` brief. The project config
  (`.multiplexeur/config.toml`) adds `-a never -s workspace-write`.
- `src/mcpconfig.rs:204-234` wires the mx MCP server per worker with
  `--no-daemon`, `-c mcp_servers.mx=…`, and `approval_policy="never"`.
- `src/main.rs:796-859` (`cmd_doctor`) checks tmux, the harness binaries, and
  the count of live sessions. It cannot distinguish "pane alive" from "thread
  resumable".

The consequence: `mx` models a worker as a tmux pane plus a text task. Every
lifecycle action (`restart`, `restore`) is a relaunch. Nothing in the current
design can answer "what did this worker actually do?" after its pane is gone,
short of scraping the terminal.

Two consequences are already handled by the launch defaults. Codex is started
with `-a never -s workspace-write`, so a worker never stalls on its first
approval prompt, and with `--no-alt-screen`, so the pane keeps the scrollback
that `mx worker capture`, `read_worker` and the `wait_workers` stable-output
heuristic read. `mx doctor` warns when a configured Codex harness omits either.
The MCP server's `default_tools_approval_mode = "approve"` is inert under
`-a never`; it only guards a globally installed server running with an
interactive approval policy.

A third gate sits before either of those: on a directory Codex has not seen it
opens on `Trust this folder?` and never runs the task. No launch flag disables
that prompt, and passing `projects."<dir>".trust_level = "trusted"` through
`-c` did not suppress it in a probe. Writing the entry into an effective config
layer did. `mx` therefore writes a per-worker profile at
`$CODEX_HOME/mx-<worker>.config.toml` and launches Codex with `--profile`; the
file trusts only the worker's own directory and is rewritten on each launch.

## Recommended direction

The cheapest credible step is to give the worker record a Codex identity and
use it on the paths that already exist.

1. **Record the thread.** Add a Codex thread field (for example
   `codex_thread: Option<String>`) to the worker record and the JSON surfaces,
   defaulting to empty for every other harness. Populate it from a
   `SessionStart` hook that appends `{mx session, session_id, transcript_path}`
   to `.multiplexeur/codex-sessions.jsonl` (after one review with `/hooks`),
   or from `codex exec --json` if a non-interactive worker mode is added later.
2. **Resume on restart and restore.** In `respawn_record`, when the harness is
   `codex` and a thread ID is known, build `codex resume <id>` (interactive)
   instead of `codex <task>`. Keep the current fresh launch as the fallback
   when there is no ID or the resume fails. Preserve `kill`/`kill --forget`
   semantics: do not archive or delete a thread implicitly.
3. **Make the status honest.** `doctor` should report, per worker, whether the
   pane is live and whether a recorded thread exists and is resumable. A
   `codex archive` performed outside `mx` should show as archived rather than
   running or missing.
4. **Adopt the app-server only when a programmatic owner is needed.** It gives
   `thread/list` with `sourceKinds`, `thread/name/set`, `turn/steer`, and
   structured events without terminal scraping. It also changes who owns the
   session: today tmux owns the process and `mx` is a short-lived client. A
   tmux-hosted TUI plus a side app-server is the intermediate option; a pure
   app-server owner is the larger redesign.

Two details to decide before implementing:

- **Naming.** `thread/name/set` and the TUI `/rename` both set a user-facing
  name. Setting it to the `mx` worker name makes `codex resume` usable by name,
  but names are not unique; keep the UUID as the authoritative key and the name
  as a convenience.
- **Cleanup policy.** On `kill`, `done`, or `--forget`, decide whether to leave
  the rollout, archive it, or delete it. The Codex verbs map cleanly:
  `kill --forget` is a natural `codex delete`, `kill` is a natural leave-alone,
  and a future `mx archive` is a natural `codex archive`. None of this should
  happen implicitly until the policy is written down.

## Verified, unverified, and version-dependent

### Verified by probe

Environment: `codex-cli 0.167.2`, isolated `CODEX_HOME`,
`model = logfare/deepseek-v4.1-flash-1017` through the local provider.

| Claim | Evidence |
| --- | --- |
| `exec --json` starts with `thread.started.thread_id` | `codex exec --json 'Reply with exactly: probe-ok'` printed `{"type":"thread.started","thread_id":"01a1d1a0-…"}` |
| `exec resume <id>` keeps the same thread ID | resumed stream printed the same ID and `resumed-ok` |
| `exec fork <id>` creates a new thread | fork printed a new ID; its `session_meta.forked_from_id` named the source |
| Archive moves the rollout and blocks resume/fork | `codex archive <id>` then `exec resume` → `session … is archived`; `codex unarchive` then fork succeeded |
| `SessionStart`/`Stop`/`SessionEnd` payloads carry `session_id` | append-to-file hook produced all three records, in order |
| Hooks require trust or bypass | same hook wrote nothing until `--dangerously-bypass-hook-trust` |
| `thread/start` returns an ID before any turn | app-server probe printed `id` and `sessionId` |
| `thread/resume` accepts `excludeTurns` and returns `idle` | app-server probe printed `"status":{"type":"idle"}` |
| `thread/name/set` persists the name | after the call, `thread/resume` returned `"name":"mx-worker-test"` |
| `thread/list` defaults to interactive sources | `exec` threads appeared only with `sourceKinds:["exec"]` |
| `exec` does not write `session_index.jsonl` | index file absent after a full `exec` run in the isolated home |
| A failed turn still creates a rollout | the 401 probe left a `rollout-…jsonl` with `session_meta` |
| `mx`'s Codex launch shape is accepted | `codex -a never -s workspace-write -c 'developer_instructions="probe brief"' --no-daemon --help` exited 0 |

### Documented but not re-probed here

- `tui.resume_cwd` prompts and its `current`/`session` values.
- `modelProviderMismatch` on resume after a provider change.
- `codex queue --thread … --resume` against a live daemon.
- `SessionEnd` idle timeout (30 minutes) and archive/delete triggering it.
- `thread/turns/list`, `thread/items/list`, `thread/revert`, and pagination in
  a migrated legacy store.

### Version-dependent

- Hook trust: the persisted `[hooks.state]` hash and the bypass flag exist in
  0.167.2, but the hash input and format can change. Codex recomputes it when
  the hook is reviewed, so any automation must treat the entry as opaque rather
  than hard-coding a value.
- `thread/list` defaults and `sourceKinds` names are app-server schema details;
  check the generated schema for the installed binary before depending on
  them.
- `session_index.jsonl` is a TUI convenience, not a stable API. Rollouts and
  the SQLite `threads` table are the durable sources.

## Sources

- Codex CLI: <https://learn.chatgpt.com/docs/codex/cli>
- Developer commands (`resume`, `fork`, `archive`, `queue`, `exec`):
  <https://learn.chatgpt.com/docs/developer-commands?surface=cli>
- App server (threads, turns, archive, list):
  <https://learn.chatgpt.com/docs/app-server>
- Non-interactive mode (`exec`, `--json`, `--ephemeral`, resume):
  <https://learn.chatgpt.com/docs/non-interactive-mode>
- Codex SDK (`startThread`, `resumeThread`):
  <https://learn.chatgpt.com/docs/codex-sdk>
- Hooks (`SessionStart`, `SessionEnd`, `Stop`, payload fields, trust):
  <https://learn.chatgpt.com/docs/hooks>
- Configuration reference (`sqlite_home`, `history.persistence`,
  `tui.resume_cwd`, `tui.alternate_screen`):
  <https://learn.chatgpt.com/docs/config-file/config-reference>
- Advanced configuration (`notify`, hook locations):
  <https://learn.chatgpt.com/docs/config-file/config-advanced>
- Notifications: <https://learn.chatgpt.com/docs/notifications>
