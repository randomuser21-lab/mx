# What a worker can do: the mx CLI

mx runs each agent in its own tmux session with its own harness, and controls it
through the `mx` binary alone. There is no server to connect to, no tool list to
advertise and no per-harness tool wiring: every worker, in every harness, has the
same handle — `mx` on its PATH, a worker name, and the environment variables mx
exports at spawn. `mx install` writes the project instructions block
and nothing else.

This is a deliberate design decision, not a gap: the CLI is the whole control
surface, so a model that can run a shell needs no protocol to drive a team. Do
not add a server back on top of it.

Three layers stack in every harness started by `mx worker spawn`:

1. **The harness's own tools.** Untouched. Claude's subagents, Codex's shell,
   Pi's and OMP's built-in tools all still work. mx workers are an *extra*
   capability, not a replacement.
2. **The mx CLI.** `mx worker spawn|list|wait|inbox|messages|send|broadcast|
   status|submit-result|watch`, plus `mx objective`, `mx feedback report` and
   `mx back`. Same verbs for the orchestrator and for a worker inside a pane.
3. **The dashboard** (`mx`, `mx tui`) for the human, who can watch,
   type into a worker, restart it or close it.

A subagent is your harness's own helper: the harness runs it for a task and
hands you the result. Use one for exploration, search, mechanical edits and
fan-out. A worker is an isolated tmux session with its own harness, context
window and terminal: it keeps running after your turn, mx tracks it and the
user can watch or steer it in the dashboard, and `--harness` can run a different
harness. Use one when the work must outlive this turn, when the user should
watch or steer it, or when it needs its own context window.

Every command documents itself: `mx worker --help` lists the verbs,
`mx worker <verb> --help` lists the exact options of one, and `mx help COMMAND`
prints the same page. `mx orchestrator-skill` prints the supervision playbook
and `--checklist` the longer reference; both are compiled into the binary, so
they are the same in every harness and every project.

## mx worker spawn

```
mx worker spawn [--name NAME] [--harness HARNESS] [--task TEXT] [-d DIR]
                [--model NAME] [--objective NAME] [--open]
                [--approve] [--no-approve] [--approve-timeout SECS]
```

Starts one worker: a record in the registry, then a detached tmux session
running the harness with the task. The calling session is recorded as the
child's parent, so the dashboard tree shows whoever actually spawned it.

- `--name, -n` is unique in the project and at most 48 characters; it becomes
  the tmux session name and the dashboard label. It is generated when omitted.
- `--task, -t` is the work to do, also accepted as the first free argument. An
  empty task opens the harness interactively instead of spawning a worker that
  waits for input.
- `--harness, -H` defaults to `general.default_harness`. Built-ins:
  `claude`, `codex`, `freebuff`, `omp`, `pi`, `freepi`, `opencode`,
  `unharnessed`; `mx config` lists what this machine has configured.
- `--dir, -d` defaults to the project root.
- `--model, -m` pins a model on the harness command line, where the harness's
  `model_args` template says, and the record keeps it so a restart relaunches
  the same model. A harness with no `model_args` rejects the flag instead of
  dropping it; `mx models HARNESS` lists what a harness offers.
- `--objective, -O` names the shared goal this worker belongs to; the slug goes
  on the record and the document is folded into the brief (see "Shared
  objective").
- `--open` attaches to the new session.
- `--approve` records the worker as `pending` and stops: the harness starts
  only after `mx worker approve NAME`. `--no-approve` is the per-spawn
  countermand to `general.default_approve`, and `--approve-timeout SECS`
  denies a request nobody answers. `0` means wait forever; leaving the flag out
  uses `general.approve_timeout_secs`, itself `0` by default.

Approval is a help for the human, not a security barrier: mx does not stop a
worker from approving what it asked for, or from spawning with `--no-approve`.

Output is one line, `SESSION  NAME  HARNESS`. A worker left pending prints
`NAME  HARNESS  pending approval` and the approve command instead. When the
harness started but its task could not be typed into the pane, the worker is
kept, the message says how to send the task, and the exit status is 1.

Nesting is bounded by `general.max_depth` (default 4; `0` disables spawning
from inside a worker): a spawn deeper than that fails with "worker nesting limit
reached".

## mx worker spawn-team

```
mx worker spawn-team SPEC.json [--open] [--approve|--no-approve]
                       [--max-in-flight N] [--memory-budget MB]
                       [--stream-timeout SECS] [--close-done]
mx worker spawn-team --file SPEC.json
```

Starts a whole team from one JSON spec, so a team a worker describes can be
replayed by hand and a team written by hand can be handed back unchanged:

```json
{
  "objective": "de-risk-mx",
  "directory": "/path/to/tree",
  "harness": "omp",
  "max_in_flight": 4,
  "stream_timeout_secs": 600,
  "workers": [
    {"name": "spawn-audit", "task": "Audit the spawn path", "harness": "omp"},
    {"name": "protocol", "task": "Check the report channel"}
  ]
}
```

Only `workers` is required, and each member needs `name` and `task`. A member
may add `harness`, `model` and `memory_mb`; the top-level `harness` is the
default for members that name none, and the three budget keys
`max_in_flight`, `memory_budget_mb` and `stream_timeout_secs` are the
counterparts of `--max-in-flight`, `--memory-budget` and `--stream-timeout`
(`--stream-timeout` is clamped to 1..86400 seconds). A budget that is not a
whole number is refused by name; `0` means "not set" in a spec, and the flags
refuse it.
A team is at most 512 members; a larger spec is refused before anything starts.

Every member is validated *before* the first tmux session: a bad or repeated
name, two names that map to one session, an unknown harness, an empty task or a
member that already exists fails the call with nothing started. A failure
*after* that point leaves the earlier members running — a tmux session cannot be
rolled back — and the report names exactly which ones:

```json
{"created":[{"name":"a","session":"mx-a","harness":"omp"}],
 "failed":[{"name":"b","error":"worker `b` already exists"}],
 "warnings":[{"name":"a","warning":"could not bind tmux return key: ..."}],
 "deferred":["c"]}
```

A member of `created` whose task never reached its pane has an `undelivered` key
with the reason. `deferred` appears only when a stream stopped early. `--max-in-flight` and
`--memory-budget` turn the batch into a stream: members start in spec order, at
most N at a time and only while their declared memory adds up to the budget, and
the next one starts as one finishes. A member's memory counts until its process
ends, so a harness that waits at its prompt after its report still holds it:
kill it, or pass `--close-done` (spec key `close_done`) to close the session of
each `done` member while others wait. When only finished members hold the
memory, the stream stops after two minutes. A member that declares no
`memory_mb` is assumed to cost an even share of the budget. The call returns as
soon as the last member is launched; `--stream-timeout SECS` (default 3600)
bounds the whole launch, and the members that never started are listed under
`deferred`.

Exit status is 0 when every member either started or was recorded `pending` for
approval, and 1 when no member started, when any member failed after preflight
or did not get its task, or when a stream stopped early. With approval on (`--approve`, or
`general.default_approve = true` with no flag) nothing is launched: every
member is recorded `pending` and listed in `created`, and the exit status is 0.
`--no-approve` launches even when `general.default_approve = true`.

## mx docs

```
mx docs [TOPIC|all]        # `mx --docs` is the same command
```

Prints the documentation compiled into the binary, so it answers from any
project, in a directory with no config and no mx state, and with no network.
Topics: `agents` (the default — this guide), `architecture` (the module map),
`dev-workflow` (the feature loop) and `sharp-edges` (the invariants that bite).
`mx docs list` prints one line per topic. A topic that does not exist is
refused with the list, so a prompt can tell an agent to run it blind.

## mx worker list

```
mx worker list [--json] [--name|-n NAME] [--objective|-O NAME]
```

Without `--json`: one line per worker, `NAME HARNESS STATUS AGE TASK`. With
`--json`: one array with every field per worker — `name`, `harness`, `task`,
`dir`, `session`, `created`, `updated`, `status`, `orchestrator`, `parent`,
`depth`, `socket`, `has_outbox`, `objective`, `model`, `health`, `idle` and
`last_output_secs`. `--objective` keeps only the workers of that team;
`--name` keeps only that worker and is the one-record read (the same answer as
`mx worker status NAME`, with a filter that has no arity ambiguity).
The three empty answers stay distinct: `No workers yet` for an empty project,
`No worker matches --objective X` for a filter that matched nothing, and an
`unknown worker` error for a name no record carries.

Statuses are refreshed against tmux before printing, so `status` and `health`
describe the pane now and not what was last written. `health` is `ok`,
`stalled` (the pane is alive but the harness has not written for three
minutes), `error` (the tail names a cause that will not recover) or `unknown`
(nothing has looked at tmux yet). Health never changes `status`: a wedged
harness still reads `running`, which is what `last_output_secs` and the `wait`
report are for.

## mx worker children

```
mx worker children [NAME] [--json] [--depth|-D N]
```

The workers below a parent: the calling worker by default, or `NAME`. The
orchestrator is not a worker, so it has to give `NAME`. `--depth`
walks that many parent hops down — `1` (the default) is the direct children,
`2` includes grandchildren. `--json` prints the same records as
`mx worker list --json`.

Inside a worker, naming a worker outside its own subtree is refused, with the
names that are in range; a caller with no resolvable identity at all is an
error. Without `--json` the output is the same table as `mx worker list`
(`NAME HARNESS STATUS AGE TASK`), or `No children.`

## mx worker wait

```
mx worker wait [NAME...] [--objective|-O NAME] [--parent NAME]
               [--pending] [--idle|--no-idle] [--json] [--timeout|-t SECS]
```

Blocks until a selected worker is finished. A worker counts as finished when
its status is `done`, `error`, `killed`, `paused`, `denied` or `exited`. So a
harness that crashed ends the wait with exit status 0: read the statuses, not
only the exit code. The wait returns as soon as **one**
selected worker is finished: the report lists what finished and what is still
pending, so the caller can read the result and plan the next step while the
rest keep running. With no name and no scope, it watches every worker in the
project.

Run the wait as a background job (a shell `&` or your harness's background
mode), not in the foreground: a foreground wait blocks the agent's loop until a
worker finishes or the timeout expires. Then read the result and wait again with
`--pending`: it leaves out the workers that are already finished when the wait
starts, which would otherwise end the new wait at once. They are listed after
`already finished:`, and when none is left the command returns 0 immediately.

The report is one line:

```
finished: <names>. pending: <names>. errors: <name (reason),...>. pending_approval: <names>. statuses: <name=status,...>
```

plus `. disappeared: <names>` when a worker seen during the wait is gone (or
came back under a new incarnation) at the end. `errors:` lists workers whose
health probe failed — a wedged pane or an error tail — each as `name (reason)`;
such a worker is never counted as finished, because its harness is still
running, and it ends the wait only when no other selected worker is still
working. `pending_approval:` lists workers waiting for
`mx worker approve`.

`--objective` and `--parent` are *selectors*, resolved against the registry on
every check, so a worker spawned while you wait joins the watch. `--parent ""`
waits for the root workers. Every explicit scope — names, objective or parent —
starts with the idle rule **off**: a quiet worker is usually one that is
thinking, and reporting it as finished while it is still running invites a
second wave over live workers. `--idle` turns that rule back on (six seconds of
unchanged output ends the wait early), and `--no-idle` forbids it explicitly; an
idle worker stays `pending` with `(idle)` in `statuses`, never `finished`. A
scope that matches no worker at all is an error, not a quiet success, and an
unknown requested name is an error rather than a silent timeout.

`--timeout SECS` is a whole number of seconds, defaults to 45 and is clamped to
1..120. Exit status: 0 when the wait completed (a selected worker finished,
every selected worker finished, or it ended under your own rule — an `--idle`
settle or a wedged pane under `errors:`), and 1 on a timeout with work still
unfinished, on a disappeared worker, and on an error such as an unknown name or
an empty scope. `--json` prints `{"report","timed_out","disappeared"}` instead of
the line.

When a worker is finished and its result is read, clean it up:
`mx worker kill NAME --forget` closes the session and deletes the record, and
`mx worker prune --done --yes` does it for a batch. An orchestrator that
spawns workers owns this cleanup; leaving finished sessions behind keeps their
tmux sessions and records alive.

## mx worker watch

```
mx worker watch [NAME...] [--all] [--json] [--since SEQ|TIMESTAMP]
```

Streams worker lifecycle transitions. Each tick refreshes statuses from tmux
too, so a harness that exits without calling `mx worker submit-result` still
produces a `worker.finished` event (from the synthetic `exited` state). Events
are appended to `events.jsonl` in the project state directory (`mx config`
prints that directory); the stream tails that log, so events are not lost
between watchers. The log rotates at 4 MiB to `events.jsonl.1`. Sequence numbers
go on across a rotation, and a replay that reaches further back than those two
files says so on stderr. A `NAME` without a worker is an error.

- `--all` watches every worker (the default when no `NAME` is given).
- `--json` prints one compact JSON object per event (NDJSON).
- `--since SEQ|TIMESTAMP` replays events after a sequence number (or since a
  unix timestamp in seconds) instead of starting at the current end of the log.

Each event carries `seq`, `event` (`worker.spawned`, `worker.status` or
`worker.finished`), `name`, `status`, `prev_status`, `exit_code`, `report`,
`dir`, `harness`, `incarnation` and `ts`. `report` is the summary of the latest
result line when the worker wrote one. A `worker.status` event with a finished
status is no new end: a message that did not arrive had reopened the worker, which
got its status back. It carries `since`, the time its last turn began.
`"reopened":true` marks a worker set to work again after an `exited`.

The finish hook runs once each time a worker finishes, in the background:

```toml
[notifications]
on_worker_finish = "command"
```

mx runs the command with `/bin/sh -c` and exports `MX_WORKER_NAME`,
`MX_WORKER_STATUS`, `MX_WORKER_DIR` and `MX_WORKER_REPORT` (plus
`MX_WORKER_EXIT_CODE` when known, `MX_WORKER_EVENT`, `MX_WORKER_INCARNATION`
and `MX_PROJECT`). A status is finished when it is done, error, exited, killed,
denied or paused. A worker that a message or a restart set to work again finishes
again. `exited` is what mx concludes from tmux: when it takes that back and
concludes it again, the hook does not run a second time, but a report that follows
does run it.

mx has no background service. A worker that submits a result triggers the hook
itself, but a harness that just exits is noticed by the next mx command that
reads the workers. Keep a watch, a wait or the dashboard running if the hook must
not be late.

## mx worker capture

```
mx worker capture NAME [--lines|-n N] [--json]
```

The worker's terminal, printed as tmux shows it: the pane text and nothing
else, so a caller never has to strip a header. `--lines` defaults to 80.
`remain-on-exit` keeps the pane after the harness exits, so this still works on
a finished worker and returns its final answer; text passes through the
sanitising display path before it reaches the terminal. Any worker of the project
can be read, from anywhere: capture has no subtree scope.
`--json` returns `name`, `session`, `status` and `output`.

## mx worker inbox

```
mx worker inbox [NAME] [--all] [--json] [--since CURSOR] [--reset]
```

The report channel. A worker appends one JSON value per line to
`<dir>/sandbox/<name>/OUTBOX.jsonl`; `mx worker submit-result` writes the
result line, and a worker may append its own.

A read returns the complete lines that appeared since *this reader's* last
committed read. Human output is `name:LINE  <json>` per line, with a malformed
line printed as `name:LINE  invalid JSON: <text>` instead of swallowed. `--json`
returns `{"name":…,"cursor":…,"lines":[{"line":N,"json":VALUE}],"skipped":N}`;
a malformed line carries its bytes as `{"line":N,"json":null,"text":RAW}`, so
`null` means "not JSON" and never "the value null".
`--all --json` returns `{"workers":{"<name>":{"cursor":…,"lines":[…],"skipped":N}}}`
and only for workers that actually have an outbox. One that cannot be read has
an `error` key there; the others are still returned, and the exit status is 1. A
worker with no outbox yet prints `NAME: no OUTBOX.jsonl yet (path)` rather than an error.

One read reads at most 4 MiB of complete lines. A file bigger than that is
read in several passes: the cursor stops at the last complete line and the
rest arrives on the next read, with a stderr warning when a pass was capped.

- Inside a worker, `NAME` defaults to that worker's own outbox.
- `--all` reads every worker in your subtree that has an outbox.
- `--since CURSOR` replays from an explicit cursor without moving the stored
  one; `--reset` starts from the beginning. Both choose a starting point, so
  give one. `--since` and `--all` are exclusive, and so are a name and `--all`.
- The cursor is keyed by (emitting worker, reader) in the workers directory of
  the project state directory: the legacy (orchestrator) reader keeps
  `<stem>.inbox.cursor`, a named resolved caller gets
  `<stem>.inbox.<reader-stem>.cursor`, so two parents reading the same worker
  advance independently. Delivery is at-least-once, never exactly-once: the
  cursor is committed only after the lines are printed and flushed, so a crash
  in between replays those lines for the same reader.
- A half-written line (no newline yet) waits. A truncated file resets the
  cursor with a warning. `has_outbox` in `mx worker list --json` says whether a
  worker has one at all.

Reads are scoped to the caller's subtree: `mx worker inbox` and
`mx worker messages` (with or without `--all`) read the caller itself and its
descendants at any depth, and refuse a sibling or an uncle by name, listing the
names that are in range. The orchestrator, and a caller no record owns, still
reads every worker.

## mx worker messages

```
mx worker messages [NAME] [--all] [--json] [--since CURSOR] [--reset]
```

The message log: every message `mx worker send` and `mx worker broadcast`
delivers is appended to `<stem>.messages.jsonl` in the workers directory, one
JSON line per message, `{"ts":…,"from":…,"to":…,"text":…,"kind":"message"}` with
newlines escaped so a message is always one line. This reads that log back.

Same flags, same subtree scope and the same per-reader, at-least-once cursor
discipline as the inbox; cursors live beside the log in
`<stem>.messages.cursor` (legacy reader) and
`<stem>.messages.<reader-stem>.cursor` (named reader). The log rotates at 8 MiB
into `<stem>.messages.jsonl.1`; a failed send writes nothing, because the log
records deliveries, not intents.

## mx worker send

```
mx worker send NAME TEXT
```

Types `TEXT` into the worker's pane followed by Enter, which is how you answer
a harness that is waiting on a prompt or steer a running worker. `TEXT` is the
rest of the line, joined with spaces.

Sends to one pane are serialised by a per-pane lock and addressed to the located
pane incarnation (`pane_id`), re-verified before typing and after the composer
check: a lock failure is an error with nothing typed, and an incarnation change
is an error rather than a delivery to the successor pane. If the text is still
parked in the composer after a re-submit Enter, the send is reported as not
confirmed delivered instead of as a success. A target whose session is not live
is refused, and an empty message is rejected. Success prints nothing.

A message to a worker that is `done`, `error` or `paused` reopens it as
`running`: it can submit a second result, and a wait waits for that one. A
`waiting` worker goes back to `running` too. The status changes before the text is
typed, and changes back if the text does not arrive. A worker that is still being
launched refuses the message; retry in a moment.

The caller's name is recorded as `from` in the message log. The message thread's
counterpart from a child's side is `mx worker send` to the parent's name —
mx does not infer "my parent" for you, but the name is in `MX_PARENT` and in
`mx worker list --json`.

## mx worker broadcast

```
mx worker broadcast --objective NAME TEXT
mx worker broadcast --parent NAME TEXT
```

One message to every live worker of a scope. `--objective` addresses every live
worker spawned for that objective; `--parent` addresses every live direct child
of that worker. Give one scope: if both are given `--objective` wins. There is
no `-O` alias on this verb (unlike `wait`, `list` and `spawn`).

The caller and its ancestor chain are never targets, so an orchestrator
messaging its own team does not message itself. A dead target is reported as
`NAME: not running` in the `Failed:` list rather than skipped; a lock failure,
an incarnation change or a text still parked in the composer likewise lands in
`Failed:`, never in `Delivered:`. A finished worker whose session is still open
gets the message but stays finished: only `send` reopens one. A scope whose every live worker is dead, or
that matches nobody but the caller and its ancestors, is an error — a broadcast
to nobody must not read as success.

The report is `Delivered to: … Failed: ….` and the exit status is 1 when
nothing was delivered. The per-worker sends run concurrently (at most 8 at a
time), so a wide fan-out does not pay the per-message Enter gap serially.

## mx worker status

```
mx worker status NAME           read one worker's status, harness and health
mx worker status                inside a worker: read this worker's status
mx worker status NAME STATE     running|waiting|done|error|paused
mx worker status STATE          from inside a worker: writes the caller's status
```

The read is one line, e.g.

```
p2-inbox running (3m old), harness omp, health error (model `x` does not exist for the provider)
```

and it adds the health clause only when the harness is not healthy, so a wedged
worker (status still `running`) is distinguishable from a working one. The read
is the cheap check that says whether a parent should look at the terminal
before waiting further.

The write is a plain state update for a human, the dashboard or the parent, and
accepts five statuses. `killed` is not a status you can write: it is the record
of a closed tmux session, so use `mx worker kill NAME`. A worker finishes with
`mx worker submit-result`, which records the status and appends the result line
in one step; from inside a worker a self-write of `done` prints one hint saying
so and still exits 0.

The new status is affirmed (`NAME STATE`) only once the persisted record carries
it: when the call could only queue the report in the worker's status channel,
the line says `queued` until the host merge lands. Inside a worker a one-word
argument is the self-write shorthand, so a worker literally named `done` cannot
be read with `mx worker status done` — use `mx worker list --name done` (or
`--json`) for that one.

## mx worker submit-result

```
mx worker submit-result [--ok|--fail|--error] [--summary TEXT] [--files PATHS]
                        [--blocked TEXT] [--artifact PATH] [--stdin] [NAME]
```

The one command that leaves a report behind. It appends one JSON line to the
worker's outbox, then sets the status: `--ok` (the default) means `done`,
`--fail` / `--error` means `error`. A finished worker cannot finish again with
another outcome until `mx worker send` or a restart reopens it. The line is kept
even then: the command says that the status did not change, and exits 1. When the
worker's folder was moved or deleted there is no outbox to write: the command
records nothing and exits 1, and `mx worker status NAME done` still sets the status.

```
{"kind":"result","ok":true,"status":"done","summary":"…","files":["…"],
 "blocked":"","at":1700000000,"project":"…","incarnation":"…"[,"artifact":["…"]]}
```

`project` and `incarnation` say which run of which worker the line is about: the
outbox outlives a restart, and `mx worker inbox` warns about a result of an
earlier run. The summary and the blocked text are cut at 64 KiB each, with a note
in the text; longer path lists (256 KiB together) are refused. Write a long report
to a file and pass it with `--artifact`.

- `--summary` is what you did, in one line; `--files` is comma-separated;
  `--blocked` is what stopped you; `--artifact PATH` records the path of a long
  write-up (repeatable, or `--artifact=PATH`), trimmed and at most 512 bytes,
  recorded as given and not checked to exist.
- `--stdin` reads the summary from standard input. A newline would split one
  report into two JSONL lines, so line breaks are folded to spaces; a newline
  inside an `--artifact` path is escaped.
- From inside a worker the name is optional: the resolved caller supplies it.
  A worker may only submit its own result (the orchestrator may name a worker),
  and a pane or an env claim with no record behind it is refused — there is no
  record for it to complete. The outbox path is the worker's
  `<dir>/sandbox/<name>/OUTBOX.jsonl`.
- The reply is `NAME done <outbox path>` once the persisted record carries the
  status, or `NAME done queued in <path> (record still …)` when only the status
  channel took the report.
- Exit status: 0 when the recorded result is `--ok`, 1 when it is
  `--fail`/`--error` or when the record refused the status. The line is written
  either way; the exit code reports the *task* outcome, so a caller branching on `$?` never reads a failed task as a
  success.

## mx worker restart, kill, prune, approve, deny, open

```
mx worker restart NAME [--fresh] [--model NAME]
mx worker kill NAME [--forget] [--force]
mx worker prune [--done] [--failed] [--forget] [--dry-run] [--yes] [--parent NAME]
mx worker approve NAME
mx worker deny NAME [REASON]
mx worker open NAME
```

- `restart` restarts the harness in the same tmux session. The worker resumes
  its conversation when the harness can, and otherwise gets its task again;
  `--fresh` starts a new one. Omitted options keep the recorded
  values, and `--model` pins a new model (an empty value clears it). See "What a
  restart resumes" below. Refused for a worker that is pending, denied, killed or
  still starting, and for the caller's own session. Like `kill`, a worker may
  only restart its own descendants.
- `kill` closes the session and prints `NAME closed`; the record stays listed
  until `--forget`, which prints `NAME removed`. Children of the worker are
  closed with it. A worker may only close its own descendants, with or without
  `--force`. Its own session is refused — the kill would end that session before
  it could report — unless `--force` is passed.
- `prune` kills and forgets finished workers in one pass: `done` only by
  default, `--failed` for error workers, `--dry-run` to preview, `--yes` to act
  (without `--yes` and without `--dry-run` it refuses and removes nothing).
  A descendant that is not selected itself is left alone and named. So is an
  `error` that mx only read on the screen, while the session still runs: `kill`
  closes that one. Run by a worker, it only considers that worker's descendants. A
  worker that cannot be removed is named, the others still go, and the exit status
  is 1.
- `approve` launches a worker recorded `pending` by `--approve` or
  `general.default_approve`; `deny` leaves the record `denied` with the reason
  in the log and launches nothing.
- `open` attaches to the worker's tmux session; `mx back` returns to the
  orchestrator session.

### What a restart resumes

`mx worker restart` and `mx restore` continue the conversation when the harness
can. When it cannot, the worker gets its task again and mx prints a warning: work
that was half done starts over. It also gets the task when the last launch ended
before mx had typed it, unless a message was sent to it since.

| Harness | On a restart |
|---|---|
| `claude` | resumes its own conversation (`--resume ID`); starts over when mx does not find the conversation file, when the worker was spawned by an mx that recorded no id, when your `args` already choose a conversation, or when `command` is a wrapper that is not called `claude` |
| `pi` | resumes its own conversation, in a session folder mx gives to each one (`--session-dir`, Pi 0.30.0 or later); starts over when nothing was saved there, and in the same other cases as `claude` |
| `omp`, `unharnessed` | resume: mx gives each worker its own session folder |
| `freepi` | resumes the latest conversation of the folder; starts over when another free-pi worker uses the same folder |
| `freebuff` | same, but it files conversations by folder *name*: starts over when another freebuff worker has a folder of that name |
| `opencode` | opens the session it was given; mx cannot see whether it still exists, so the prompt also repeats the task and says that this is a restart; starts over when `command` is a wrapper that is not called `opencode` |
| `codex` | cannot resume: the task again |
| a custom harness | resumes with its `resume_args`; without them, the task again |

mx cannot name the conversation of a `freepi` or `freebuff` worker: both accept
the id of an existing one, but choose it themselves and mx has no safe way to
learn it.

No row was tried with the real tool yet. They follow each tool's documented
options and are tested with a fake harness.

A worker resumed with `resume_args` gets no message and reads `waiting`: send it
one. `--fresh` always starts a new conversation with the task.

## mx objective

```
mx objective list [--json]         the objectives and how many workers share them
mx objective show NAME             print one document
mx objective write NAME [--stdin] [--force|-f] [--] [TEXT...]
                                   create it; --force replaces an existing one
mx objective rm NAME               delete the document (workers keep the slug)
```

An objective is a slug plus one Markdown file in the objectives directory of the
project state directory (`mx config` prints that directory). The slug is
lowercased, accented letters are folded
to ASCII, non-alphanumerics become dashes, a name longer than 40 characters is
truncated and hashed, and an empty name becomes `worker`; every spelling of the
same name names the same objective. After `--` every word is text, so a goal can
start with a dash. `ls`, `cat`, `new`, `set`, `remove` and `delete` are accepted
as other spellings.

## mx feedback report

```
mx feedback report --feedback TEXT [--context TEXT] [--stdin]
mx feedback list [--json] [--limit N]
mx feedback prune (--before DATE | --worker NAME) [--dry-run] [--json]
mx feedback path
```

`report` appends one JSON line to a single file on the machine —
`$XDG_DATA_HOME/mx/feedback.jsonl`, else `~/.local/share/mx/feedback.jsonl`,
overridable with `MX_FEEDBACK_FILE` — together with the worker, parent,
project, session and harness mx already knows. Use it for a broken harness, a
missing capability or a confusing command: pass what happened and the context
you had (task, files, exact error, attempts). Reports are never sent anywhere;
the file rotates at 4 MiB.

The box is machine-wide rather than per project, so it survives a worktree
being removed, and it is always open to a worker: `report` (also spelled
`submit`, with `--message` as an alias of `--feedback`) is ungated. Reading it
back is not: `list`/`ls`, `path` and `prune` refuse a caller resolved as a
worker, because a worker may add to the machine-wide file and never read or
erase what other projects filed. `prune` requires a filter (`--before` takes
`YYYY-MM-DD` as midnight UTC or an RFC 3339 stamp), the two filters narrow each
other, and `--dry-run` prints what would go without writing.

## Identity and environment

Every worker is started with:

| Variable | Value |
|---|---|
| `MX_AGENT` | this worker's name (harness-facing identity) |
| `MX_WORKER` | same name; stable fallback when a harness subagent drops `MX_AGENT` |
| `MX_AGENT_SESSION` | this worker's tmux session |
| `MX_PARENT` | the worker that spawned it (empty at depth 0) |
| `MX_DEPTH` | 0 for orchestrator-spawned workers, parent depth + 1 |
| `MX_ORCHESTRATOR` | the orchestrator session to return to |
| `MX_PROJECT` | project root |
| `MX_BIN` | the absolute path of the mx binary that spawned it |
| `MX_TMUX_SOCKET` | the project's tmux socket, so nested calls stay on it |
| `MX_BRIEF` | the spawn brief as text, for a process that reads it from the environment |

These describe the worker; none of them grants anything, and none is proof of
identity (see the next section). `MX_BIN` is the binary to call when you do not
trust `mx` on PATH to be the same build, and `MX_TMUX_SOCKET` is what keeps a
nested `mx` call on the tmux server the worker was launched on. It counts only
for the project `MX_PROJECT` names: `mx --root /other` uses that project's own
server. An external `mx-<verb>` gets `MX_PROJECT` and `MX_TMUX_SOCKET` too.
`mx config --help` lists every variable mx reads.

### How the brief reaches the harness

The spawn brief is deliberately a pointer, not a manual: one line that the mx
system exists and where its text is (`mx --help`, and `mx --docs` for the
documentation compiled into the binary), the shared objective when the worker
has one, and the one completion line its parent reads back. The full rule —
worker versus subagent, every verb and flag, the supervision playbook — is one
command away, and the project block `mx install` writes carries the text a user
edits. Harnesses differ in where the brief can go.

| Harness | Brief channel | Task channel |
|---|---|---|
| `claude`, `pi`, `unharnessed` | `--append-system-prompt` | positional prompt |
| `codex` | `-c developer_instructions={brief}` | positional prompt |
| `opencode` | `--prompt` (brief, then the task) | same argument |
| `freebuff`, `freepi` | typed into the pane with the task | typed into the pane once it has painted |
| `omp` | the `<!-- mx:begin -->` block in `AGENTS.md` (`MX_BRIEF` is exported but nothing in mx reads it) | positional prompt |

A harness whose CLI refuses a positional prompt (`freebuff`, `freepi`) gets the
brief and the task typed into the pane after it paints, through the same locked
path `mx worker send` uses; a typed task never reaching the pane is a failed
spawn, reported as an error and not a success. For those harnesses, and for
`omp`, the `<!-- mx:begin -->` block `mx install` writes into the project
instructions file is the channel a restarted session also reads; for `omp` it is
the only brief channel mx has, because it installs no extension into `.omp/`.

### What each harness may do

mx adds no sandbox. A worker runs as you, with whatever the harness allows; for
most of them mx passes no permission option, so your own settings of that harness
apply, and a worker can wait on a question nobody sees. `mx worker capture` shows
it.

| Harness | What mx passes |
|---|---|
| `codex` | `-a never -s workspace-write`: never asks, writes in its working directory; `--add-dir <state>/status` so that it can report, and nothing else of the state directory |
| the others | nothing: set the options you want in `args` under `[harnesses.NAME]` |

Codex is always started with its folder marked as trusted, through a profile of
its own (`$CODEX_HOME/mx-<worker>.config.toml`); your `config.toml` is not
touched, and `mx worker kill --forget` removes the profile. Trust makes Codex
load the `.codex/config.toml` of the repository, which can declare MCP servers:
do not start a Codex worker in a repository you would not trust yourself.

## Who the caller is

The calling process is resolved without trusting its environment. The
controlling tty is matched against tmux panes across this user's tmux servers —
never an exported `TMUX_PANE`; `MX_TMUX_SOCKET` only chooses which server is
asked first — and a pane whose session has a record is that worker. The result
falls into four cases:

- **A worker**, by its pane: the normal case inside a worker session.
- **The orchestrator**: a plain terminal, your own tmux session or the
  dashboard. The environment is ignored here even when it names a worker.
- **A worker pane with no record** here (the record was deleted or is
  unreadable, or `--root` names another project): a pane on an mx project server,
  with the session prefix, or with `MX_WORKER` set. It has no invocable name and
  is never treated as the orchestrator.
- **No controlling tty** (a pipe, a script, CI): `MX_AGENT` / `MX_WORKER` is
  only a *claim*. It becomes a worker only when a record backs it.

Parentage recorded at spawn comes from this resolved caller, never from an
exported `MX_PARENT` alone. `mx worker submit-result` only ever writes the
caller's own record, so a process with no record behind it — a pane whose
record is gone, or a claim nothing backs — cannot complete anything; the
orchestrator, which has no record, may name a worker.

This boundary is advisory against a hostile same-uid process, and that limit is
assumed: a process running as the same user can forge an environment, create a
pty or detach from its tty. It shapes a well-behaved agent and stops accidental
or prompt-injected misuse from inside a pane; it is not a sandbox.

## Parent, children and the tree

- **Same verbs by default.** A parent and every child it spawns run the same
  `mx` commands. "Parent" is only a position in the tree, recorded as
  `MX_PARENT` and in the child's `parent` field.
- **The tree follows the caller.** `mx worker spawn` records the calling worker
  as the parent, and a child's own spawn records *that* child as the parent of
  its children, so `depth` and the dashboard tree stay correct at any depth.
- **Reporting direction.** A child tells its parent what happened by name
  (`mx worker send PARENT "…"`, read back with `mx worker messages`), and ends
  with `mx worker submit-result`, which the parent reads with
  `mx worker inbox NAME`. There is deliberately no `back_to_orchestrator` verb:
  agents report to their actual parent.
- **Broadcast is one level by default.** `mx worker children` reaches direct
  children; `--depth 2` reaches grandchildren through the same upward `parent`
  walk, cycle-safe at any depth. `mx worker broadcast --parent NAME` fans out
  one message to the direct children of one worker.
- **Depth limit.** `general.max_depth` (default 4) bounds nesting regardless of
  which harness asks; `0` disables spawning from inside a worker.
- **Lifecycle is shared.** `mx worker kill NAME` closes the worker and its
  children; a parent that exits does not stop its children, because tmux owns
  them. A worker may close its descendants and nobody else, `--force` or not. Its
  own session needs `--force`, because the harness would die before it reported.
- **Status is shared.** Children appear in `mx worker list --json` with
  `parent`, `depth` and their own status, and `mx worker wait` waits on them the
  same way it waits on anyone else.

## Shared objective

One document, one slug, many workers:

- `mx objective write NAME TEXT` (or `--stdin`, `--force` to replace) stores
  `<slug>.md` in the objectives directory of the project state directory.
  `mx objective list [--json]` shows the documents and how many workers share
  each, `show` prints one, and `rm` deletes it and leaves the workers that carry
  the slug alone.
- `mx worker spawn --objective NAME` records the slug on the worker and folds
  the document into its brief, truncated at 2000 characters with an explicit
  marker when longer. A worker with no slug carries `"objective":""`.
- The document is read at spawn time, never watched. Rewriting it does not reach
  a team that is already running: write the objective first, then spawn.
- An objective that was never written is still recorded: the brief says the
  document does not exist yet, `mx objective list` reports the slug under
  "workers with no document", and the worker still shares the slug so a later
  `mx worker list --objective NAME` finds it.
- `mx worker list --objective NAME` filters by slug, and `mx worker restart`
  preserves a worker's objective.

## Reading a worker's report

A worker finishes by reporting a result, not just by stopping:

1. `mx worker submit-result` writes one JSON line to the outbox and sets the
   status (`done` on `--ok`, `error` on `--fail`/`--error`). It is the
   completion channel: every worker may run it, because a worker that cannot
   report can never settle and every wait on it would block.
2. `mx worker wait` returns as soon as a selected worker's status is final,
   which is what makes a wait finish without paying the idle timeout. Run it
   in a background job so the agent loop stays free. `mx worker status NAME` is
   the cheap read in between, and `mx worker capture NAME` the terminal.
3. `mx worker inbox NAME` reads the line back, per reader and at-least-once:
   replaying a line after a crash is the same result, not a reason to drop it
   unread.

The result-line schema, the outbox path, the cursor files and the flags that
choose a starting point are in "mx worker inbox" and "mx worker submit-result"
above. `mx worker kill --forget` removes a worker's cursor with its record, and
seeds the remaining readers' cursors at the outbox's end, so a successor reusing
the name does not inherit the predecessor's results.

## What is not available

- There is no `mx worker log`/`logs`: read the terminal with
  `mx worker capture NAME`, and the project diagnostics log with `mx log`
  (failures, warnings and failed commands).
- There is no `mx worker purge` / `rm-files`: `mx worker kill --forget` closes
  the session and deletes the record, and the sandbox directory stays on disk
  for inspection.
- There is no `--deadline`/`--warn-at` on a spawn and no `--brief` flag; the
  brief is written from the config (`general.brief`, `general.brief_extra`).
- No command can promote a worker's status to `killed`: that value is the record
  of a closed tmux session, written by `mx worker kill` alone.
- A custom harness configured in `[harnesses.*]` runs with its own `command`,
  `args` and `prompt` template (default `{task}`, as a positional prompt). It may
  also set `brief_args`, `model_args`, `resume_args` and the `models` keys; mx
  fills in none of them, and has no login check for it. A name built on a
  built-in's (`codex-fast`) is driven like that built-in but inherits none of its
  settings: without a `command` it cannot start. The config still loads, with a
  warning, and `mx doctor` shows the harness as broken.

## Quick reference

| Capability | Orchestrator | Inside a worker |
|---|---|---|
| Spawn its own workers | `mx worker spawn` | `mx worker spawn`, until `max_depth` |
| Spawn a team | `mx worker spawn-team --file SPEC.json` | same |
| Wait for workers (in a background job) | `mx worker wait [NAME…]`, `--objective`, `--parent`, `--pending` for the rest | same |
| Clean up a finished worker | `mx worker kill NAME --forget` (or `mx worker prune --done --yes`) | same, own descendants only |
| List every worker | `mx worker list --json` | same |
| List its children | `mx worker children NAME` | `mx worker children` |
| Read a terminal | `mx worker capture NAME` | same, any worker |
| Read reports | `mx worker inbox NAME` | `mx worker inbox` reads its own |
| Read messages sent to a worker | `mx worker messages NAME` | `mx worker messages` reads its own |
| Steer one worker | `mx worker send NAME TEXT` | same |
| Steer a team | `mx worker broadcast --objective NAME TEXT` | same |
| Read / set a status | `mx worker status NAME [STATE]` | `mx worker status [STATE]` |
| Finish | `mx worker submit-result` | `mx worker submit-result` (always available) |
| Report a problem to the human | `mx feedback report --feedback TEXT` | same |
| Share a written objective | `mx objective write NAME TEXT` then `--objective` at spawn | pass the goal in the task |
| Rewrite an objective | `mx objective write NAME TEXT --force` | yes, and `mx objective rm` too: the document is shared state with no caller gate, so every worker of a team can rewrite the goal its siblings spawned from |
| Return to the orchestrator | `mx back` | `mx back` |
| Watch, type, restart, close | `mx`, `mx tui` | n/a |

## Source map

| Concern | File |
|---|---|
| Verb table: aliases, flags, free-text arity, help index, brief command list | `src/vocabulary/surface.rs` |
| Static help pages, the text `--help` prints | `src/vocabulary/help.rs` |
| Verb dispatch and global options | `src/cli/dispatch.rs`, `src/cli/globals.rs` |
| Spawn, team spawn, restart, kill, wait, status transitions | `src/worker/`, `src/commands/spawn.rs`, `src/commands/lifecycle.rs`, `src/commands/status.rs` |
| Caller resolution (pane tty, env fallback) and launch environment | `src/identity.rs`, `src/worker/spawn_support.rs` |
| Worker record, JSON store, flock, tree order | `src/registry/` |
| Which result line speaks for a worker, event log and finish hook | `src/registry/result.rs`, `src/registry/events.rs` |
| What a restart resumes | `src/worker/conversation.rs`, `src/harness/builtins/` |
| Inbox/outbox, cursors, result line | `src/inbox/` |
| Message log and per-pane sends | `src/messages/`, `src/worker/session.rs`, `src/worker/broadcast.rs` |
| Shared objective document and slug | `src/objective.rs`, `src/commands/objective.rs` |
| Feedback box | `src/commands/feedback.rs` |
| Harness specs (args, brief channel, model handling) | `src/harness/builtins/` |
| Brief and the project instructions block | `src/config/brief.rs`, `src/config/instructions.rs` |
| Contract tests for argv, env and JSON shapes | `tests/` |

