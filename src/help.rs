//! The static help pages. They answer before any config loads or filesystem
//! access, so a broken project cannot hide the documentation an agent asked
//! for.
pub(crate) const HELP: &str = r#"mx — workers in isolated harness sessions

Usage:
  mx                         open the worker dashboard
  mx master                  browse every project's workers from one screen
  mx init                    create .mx/config.toml
  mx worker list [--json]    list workers and their sessions
  mx worker children [NAME] [--json] [--depth N]  list a worker's children
  mx worker spawn --name NAME [--harness H] [--task TEXT] [-d DIR]
                    [--model NAME] [--sandbox PROFILE]
                    [--mx-tools all|parent-only|none|LIST]
                    [--objective NAME] [--open]
  mx worker spawn-team --file SPEC.json  start a whole team from one spec
  mx worker open NAME       jump into a worker session
  mx worker send NAME TEXT  send a prompt to a worker
  mx worker capture NAME    read a worker terminal
  mx worker inbox [NAME] [--all] [--json] [--since CURSOR] [--reset]
                             read what workers wrote to their OUTBOX.jsonl
  mx worker messages [NAME] [--all] [--json] [--since CURSOR] [--reset]
                             read what callers messaged to workers
  mx worker broadcast --objective|--parent NAME MESSAGE
                             one message to every live worker of a scope
  mx worker status NAME       read one worker's status, harness and health
  mx worker status NAME STATE  running|waiting|done|error|paused
  mx worker status done     (from a worker: uses MX_AGENT)
  mx worker submit-result [--ok|--fail] [--summary TEXT]
                             record a result and set the status
  mx objective list|show|write|rm  the shared goal a team answers to
  mx feedback report --feedback TEXT [--context TEXT]
                              save a worker's problem report to the machine
  mx feedback list [--json] [--limit N]  read the machine-wide feedback box
  mx feedback prune (--before DATE | --worker NAME) [--dry-run]
                             drop old reports from the feedback box
  mx feedback path            print where the feedback box lives
  mx worker wait [NAME...] [--objective NAME]  wait until they finish
  mx worker restart NAME [--fresh] [--sandbox P|none] [--mx-tools ...]
                             [--model N]  restart; OMP resumes unless --fresh
  mx worker kill NAME [--forget] [--force]  close it; --forget deletes the record
  mx worker prune [--done|--failed] [--forget] [--dry-run] [--parent NAME]
                             bulk-remove finished workers, optionally one subtree
  mx worker approve NAME      start a worker spawned with --approve
  mx worker deny NAME [REASON] refuse one; the record stays as `denied`
  mx lock acquire NAME [--slots N] [--ttl D] [--wait D] [--owner NAME]
                             hold one of N tokens; -- CMD runs under it
  mx lock status NAME [--json]  who holds the tokens, who waits
  mx lock release NAME --token ID  release a token this process holds
  mx back                    return to the orchestrator session
  mx doctor                  check tmux, harness commands and config
  mx log [--lines N]         read the project diagnostics log
  mx history [--lines N]     global audit trail of every mx call and error
  mx config                  show the project root, config files and harnesses
  mx mcp                     run the MCP server on stdio (used by harnesses)
  mx mcp install             prepare native MCP wiring for each harness
  mx models [HARNESS] [--json]  list the models a harness offers
  mx install claude|codex|prime|pi|omp|freepi|freebuff|fx|jcode|opencode|unharnessed
                                        install mx into the harness's own config
  mx restore                 recreate workers lost to a reboot
  mx sandbox --help          explain [sandboxes.NAME] isolation profiles
  mx orchestrator-prompt     print notes meant for the orchestrator
  mx orchestrator-skill      print the supervision playbook; --checklist
                              prints the full reference

Global options:
  --root DIR                 project root (default: current directory)
  --socket NAME              tmux socket
  --version, -V              print the build identity

Examples:
  mx worker spawn --name auth --harness claude --task "Audit the auth flow"
  mx worker spawn --name tests --harness codex --task "Add tests for parser.rs"
  mx worker spawn --name audit --sandbox strict --mx-tools parent-only \
      --task "Read the config and report to me"
  mx objective write de-risk-mx "Harden the spawn path" --force
  mx worker spawn --name api --objective de-risk-mx --task "Audit spawn"
  mx worker open auth

Sandbox profiles live in [sandboxes.NAME]; see `mx init`. `--mx-tools`
limits which mx tools the worker may call: `all`, `parent-only`, or a
comma-separated list such as `message_parent,read_worker`.

The old top-level spellings still work as aliases: `mx list` (or `ls`),
`mx spawn` (or `new`), `mx open` (or `attach`, `go`), `mx send`,
`mx capture` (or `tail`), `mx read`, `mx message`, `mx wait`, `mx status`,
`mx restart`, `mx kill` (or `rm`, `delete`) and `mx back` (or `home`).
`mx inbox`, `mx children`, `mx submit-result` and `mx spawn-team` have no
top-level alias; use `mx worker inbox|children|submit-result|spawn-team`.

Every command answers --help: mx worker spawn --help prints that command's
options, mx sandbox --help explains the [sandboxes.NAME] profiles, and
mx help COMMAND prints the same page.
"#;

/// Worker overview, printed for "mx worker --help" and whenever a help flag
/// appears in a payload position where a precise page cannot be inferred.
const WORKER_HELP: &str = r#"mx worker — manage workers in their own tmux sessions

Usage:
  mx worker list [--json]                    list workers and their sessions
  mx worker children [NAME] [--json] [--depth N] list a worker's children
  mx worker spawn ...                        start a worker (see below)
  mx worker spawn-team --file SPEC.json      start a whole team from one spec
  mx worker open NAME                        attach to a worker's session
  mx worker send NAME TEXT                   type a message into a worker
  mx worker capture NAME [--lines N] [--json]
                                             read a worker's terminal
  mx worker inbox [NAME] [--all] [--json]    read what workers reported
  mx worker messages [NAME] [--all] [--json] read what was messaged to workers
  mx worker broadcast --objective|--parent NAME MESSAGE
                                             one message to a whole scope
  mx worker status NAME                        read status, harness and health
  mx worker status NAME STATE                  running|waiting|done|error|paused
  mx worker submit-result [--ok|--fail] ...  record a result and set the status
  mx worker wait [NAME...] [--objective NAME] [--parent NAME]
                                             wait for workers to finish
  mx worker restart NAME [--fresh] [--sandbox P|none] [--mx-tools ...]
                                             [--model N]  restart; OMP and Prime resume
  mx worker kill NAME [--forget] [--force]   close it; --forget drops the record
  mx worker prune [--done] [--failed] [--forget] [--dry-run]
                                             bulk-remove finished workers

Run "mx worker <subcommand> --help" for one command's options.
"#;

/// The page an agent reads before spawning. It must list every option the
/// parser accepts: the generic index here is what sent agents into mx's
/// source tree to find out whether a flag exists.
const WORKER_SPAWN_HELP: &str = r#"mx worker spawn — start a worker in its own tmux session

Usage:
  mx worker spawn --name NAME [--harness HARNESS] [--task TEXT] [-d DIR]
                  [--model NAME] [--sandbox PROFILE]
                  [--mx-tools all|parent-only|none|LIST]
                  [--objective NAME] [--open]
                  [--approve] [--approve-timeout SECS]

Options:
  --name, -n NAME      worker name, unique in this project (max 48 characters)
  --harness, -H NAME   configured harness name; defaults to
                       general.default_harness. Built-ins are claude, codex,
                       prime, pi, omp, freepi, freebuff, fx, jcode, opencode and
                       unharnessed;
                       "mx config" lists what is configured.
  --task, -t TEXT      the work to do; also accepted as the first free
                       argument. Empty opens the harness interactively.
  --dir, -d DIR        working directory (default: the project root)
  --model, -m NAME     pin the model this worker runs, e.g. sonnet or opus.
                       The flag is placed where the harness's model_args
                       template says, and kept on the record so a restart
                       relaunches the same model. "mx models HARNESS" lists
                       what a harness offers. A harness with no model_args
                       rejects the flag instead of dropping it.
  --sandbox, -S NAME   run inside a [sandboxes.NAME] profile; see
                       "mx sandbox --help". "none" disables it for this worker.
  --mx-tools SPEC      which mx tools the worker may call: all, parent-only,
                       none, or a comma-separated list such as
                       message_parent,read_worker. `set_worker_status:self`
                       allows a worker to report only its own status, and
                       `navigate` allows `mx back` / `mx worker open`. A child
                       can only narrow its parent's policy, never widen it.
                       "none" still allows `mx worker submit-result`.
  --objective, -O NAME shared objective this worker belongs to. The slug goes
                       on the record and the text of
                       .mx/objectives/NAME.md is folded into the
                       brief, so a whole team starts from the same goal.
                       "mx objective --help" writes and lists them.
  --open               attach to the new session after starting it
  --approve            record the worker and stop: the harness starts only
                       after "mx worker approve NAME". The request is visible
                       in "mx worker list" as `pending`, and the inbox is not
                       consumed until it is approved.
  --no-approve         the opposite, for a project that sets
                       general.default_approve = true and wants one spawn
                       without a human.
  --approve-timeout S  deny the request if nobody answers within S seconds;
                       0 (the default) waits forever. The deadline is stored
                       on the record, so it survives a restart.

Examples:
  mx worker spawn --name auth --harness claude --task "Audit the auth flow"
  mx worker spawn --name audit --sandbox strict --mx-tools parent-only --task "Read the config"
  mx worker spawn --name api --objective de-risk-mx --task "Harden the spawn path"
  mx worker spawn --name migrate --approve --task "Run the migration"
  mx worker approve migrate    then, and only then, it starts
  mx worker deny migrate "not now"

Afterwards:
  mx worker list --json    machine-readable state
  mx worker capture auth   what its terminal shows now
  mx worker wait auth      block until it finishes
"#;

const WORKER_SPAWN_TEAM_HELP: &str = r#"mx worker spawn-team — start several workers from one spec

Usage:
  mx worker spawn-team --file SPEC.json [--open]
  mx worker spawn-team SPEC.json

The spec is the same object the MCP `spawn_team` tool accepts, so a team an
worker describes can be replayed by hand and a team written by hand can be
handed to a worker unchanged:

  {
    "objective": "de-risk-mx",
    "directory": "/path/to/tree",
    "sandbox": "strict",
    "mx_tools": "parent-only",
    "workers": [
      {"name": "spawn-audit", "task": "Audit the spawn path", "harness": "omp", "model": "opus"},
      {"name": "protocol", "task": "Check the report channel", "mx_tools": "none"}
    ]
  }

Only "workers" is required; each member needs a "name" and a "task". A member
that names no harness gets general.default_harness. A member may set its own
"mx_tools", which must be narrower than the team's, and its own "model" (pinned
on that member's harness command line, refused when the harness config has no
model_args). A member may also declare "memory_mb", the memory it expects to
use; the streaming budget reads it.

Streaming
---------
By default every member starts at once. --max-in-flight N and --memory-budget
MB turn the batch into a stream: members start in spec order, at most N at a
time, and only while the memory the running members declare adds up to MB. As
a member finishes (or its session dies) the next one takes its place. A member
that declares no memory_mb is assumed to cost an even share of the budget, so
--memory-budget alone runs one member at a time unless members declare their
own footprint.

The call still returns once, with one report: it is synchronous from the
caller's point of view. The price is --stream-timeout SECS (default 3600): a
member that has not settled by then stops the stream, and the members that
never started are listed in "deferred" instead of blocking forever. A team that
was never fully started exits 1.

Every member is checked before the first tmux session starts, so a bad name, a
repeated name, two names that map to the same session, an unknown harness or a
Prime member fails the whole call and starts nothing. tmux sessions cannot be
rolled back, so a failure after that point leaves the earlier members running;
the report names exactly which ones.

The report is one JSON object on stdout:

  {"created":[{"name":…,"session":…,"harness":…}],
   "failed":[{"name":…,"error":…}],
   "warnings":[{"name":…,"warning":…}],
   "deferred":["name",…]}       only when a stream stopped early

Exit status is 0 when the whole team started, 1 when none did or when a stream
stopped early and left members deferred.

Options:
  --file, -f PATH      path to the JSON spec
  --open               attach to the first created session
  --max-in-flight N    at most N members running at once
  --memory-budget MB   declared memory the running members may add up to
  --stream-timeout S   seconds to wait for a member to settle (default 3600)

Afterwards:
  mx worker list --objective de-risk-mx     the team and its statuses
  mx worker wait --objective de-risk-mx     block until the team is done
  mx objective show de-risk-mx              the goal they started from
"#;

const WORKER_LIST_HELP: &str = r#"mx worker list — list workers in this project

Usage:
  mx worker list [--json] [--objective NAME]

Without --json: one line per worker (name, harness, status, age, task).
With --json: an array with every field per worker: name, harness, task, dir,
session, created, updated, status, orchestrator, parent, depth, socket,
prime_session_file, prime_session_id, sandbox, mx_tools, has_outbox, objective,
model, health, idle and last_output_secs. --objective keeps only the workers of that
team.

health is "ok", "stalled" (the pane is alive but its harness has not written
for three minutes), "error" (the pane's tail names a cause that will not
recover: a 404 naming a model, an unreachable provider, a read-only sandbox
mount, an exhausted quota) or "unknown" (nothing has looked at tmux yet).
last_output_secs is how long ago the pane last wrote, or null. health never
changes status: a wedged harness still reads "running".
"#;

const WORKER_CHILDREN_HELP: &str = r#"mx worker children [NAME] — list the workers below a parent

Usage:
  mx worker children [NAME] [--json] [--depth N]

Prints the workers whose parent is this session (MX_AGENT, or MX_WORKER), or the
worker NAME when one is given.
--depth N walks N parent hops down, so --depth 2 includes grandchildren;
1 is the direct children and the default.

--json prints the same records as `mx worker list --json`. This is the read
behind the message_children tool, and it is gated as message_children.
"#;

const WORKER_OPEN_HELP: &str = r#"mx worker open NAME — attach to the worker's tmux session

Usage:
  mx worker open NAME

Use "mx back" inside a worker to return to the orchestrator session.
"#;

const WORKER_SEND_HELP: &str = r#"mx worker send NAME TEXT — type a message into a worker

Usage:
  mx worker send NAME TEXT

TEXT is sent as keys followed by enter, so it can answer a harness that is
waiting on a prompt.
"#;

const WORKER_CAPTURE_HELP: &str = r#"mx worker capture NAME [--lines N] [--json] — read a worker's terminal

Usage:
  mx worker capture NAME [--lines N] [--json]

--lines N (default 80) limits how much scrollback is read. The capture still
works after the harness exits: remain-on-exit keeps the final output visible.
--json returns name, session, status and output.
"#;

const WORKER_INBOX_HELP: &str = r#"mx worker inbox — read what a worker wrote to its outbox

Usage:
  mx worker inbox [NAME] [--all] [--json] [--since CURSOR] [--reset]

A sandboxed worker appends one JSON value per line to
<dir>/sandbox/<name>/OUTBOX.jsonl. The inbox returns the complete lines that
appeared since the last read and stores its position in
.mx/workers/<stem>.inbox.cursor, so nothing is returned twice.

  --all     every worker in your subtree that has an outbox; --json returns a dict per worker
  --json    machine-readable output
  --since   replay from a cursor without moving the stored one
  --reset   start over from the beginning

Inside a worker, NAME defaults to that worker's own outbox, and both --all and
NAME stop at its subtree: its own reports and its descendants'. A sibling or an
uncle is refused by name, with the names that are in range. The orchestrator
(no worker identity) reads every worker, as before.

A half-written line (no newline yet) waits. A malformed line comes back with
"json": null and raises "skipped". A missing file reads as empty, and a
truncated one resets the cursor with a warning.
"#;

const WORKER_MESSAGES_HELP: &str = r#"mx worker messages — read what callers messaged a worker

Usage:
  mx worker messages [NAME] [--all] [--json] [--since CURSOR] [--reset]

Every message `mx worker send` (and every mx messaging tool) delivers to a
worker is appended to .mx/workers/<stem>.messages.jsonl, one JSON
line per message: {"ts":..., "from":..., "to":..., "text":..., "kind":"message"}.
This reads that log back. The cursor discipline is the inbox's: a plain read
advances the stored position (.mx/workers/<stem>.messages.cursor),
--since replays from a cursor without consuming, --reset starts over.

  --all     every worker in your subtree that has a message log; --json returns a dict per worker
  --json    machine-readable output
  --since   replay from a cursor without moving the stored one
  --reset   start over from the beginning

Inside a worker, NAME defaults to that worker's own log, and both --all and NAME
stop at its subtree, exactly like the inbox: a sibling's or an uncle's log is
refused by name, with the names that are in range.

A failed send writes nothing: the log records deliveries, not intents. Run
inside a worker, it is gated like read_worker (the `messages` arm of the
CLI gate).
"#;

const WORKER_BROADCAST_HELP: &str = r#"mx worker broadcast — one message to every live worker of a scope

Usage:
  mx worker broadcast --objective NAME MESSAGE
  mx worker broadcast --parent NAME MESSAGE

--objective addresses every live worker spawned for that objective;
--parent addresses every live direct child of that worker. The caller and
its ancestors are never targets (run from a worker, the caller is excluded
by name; the orchestrator's plain CLI has no exclusion). A scope that
matches nothing is an error, matching wait_workers. Dead workers are
reported as "NAME: not running" in the Failed list instead of being
skipped. The per-worker sends run concurrently (at most 8 at a time), so a
wide fan-out does not pay the per-message Enter gap serially.

The report is "Delivered to: ... Failed: ..."; exit code 1 when nothing was
delivered. Run inside a worker, it is gated like message_objective.
"#;

const WORKER_STATUS_HELP: &str = r#"mx worker status NAME [STATE] — read or update a worker's status

Usage:
  mx worker status NAME           print one worker's status, harness and health
  mx worker status                inside a worker: print this worker's status
  mx worker status NAME STATE     running|waiting|done|error|paused
  mx worker status STATE          from inside a worker: uses MX_AGENT/MX_WORKER

The read is one line, e.g.
  p2-inbox running (3m old), harness omp, health error (model `x` does not exist for the provider)
and it adds the health clause only when the harness is not healthy, so a wedged
worker (status still "running") is distinguishable from a working one.

A worker reports completion with: mx worker status done

This sets a status and nothing else. To report a result your parent can read
back, use `mx worker submit-result` instead: it records the status and appends
one structured line to your outbox.

`killed` is not a status you can write: it is the record of a closed tmux
session, so use `mx worker kill NAME`.

Inside a worker a one-word argument is the self-write shorthand, so a worker
literally named `done` cannot be read as `mx worker status done`: use
`mx worker list --json` for that one.
"#;

pub(crate) const OBJECTIVE_HELP: &str = r#"mx objective — the shared goal a set of workers answers to

Usage:
  mx objective list [--json]         list objectives and how many workers share them
  mx objective show NAME             print one objective's document
  mx objective write NAME [TEXT...]  create or replace it (--stdin to pipe, --force)
  mx objective rm NAME               delete the document (workers keep the slug)

An objective is a slug plus one Markdown file:
  .mx/objectives/<slug>.md

`mx worker spawn --objective NAME` records the slug on the worker and folds the
document into its brief, so every worker of a team starts from the same text
instead of from a task string repeated by hand. The file is written by the
orchestrator and read at spawn time: rewriting it does not change a team that is
already running. The slug is lowercased, non-alphanumerics become dashes, and
`--objective` accepts any spelling of the same name.
"#;

pub(crate) const FEEDBACK_HELP: &str = r#"mx feedback — the machine-wide problem box

Usage:
  mx feedback report --feedback TEXT [--context TEXT] [--stdin]
  mx feedback list [--json] [--limit N]
  mx feedback prune (--before DATE | --worker NAME) [--dry-run] [--json]
  mx feedback path

`report_feedback` (MCP) and `mx feedback report` (CLI) are the same channel: one
JSON line appended to a single file on this machine. Reports from every project
land there, so they survive a worktree being removed. Each line carries what
went wrong, the context the worker supplied, and the worker, parent, project,
session and harness mx already knows.

Options for report:
  --feedback TEXT   what went wrong (required unless --stdin)
  --context TEXT    what the worker had at the time: task, files, error, attempt
  --stdin           read --feedback from standard input (multiline allowed)

Both values are opaque: text beginning with `--` inside them is stored as-is.
Quote a value with spaces or a whole command line, e.g.
`--context "wait failed: mx worker wait --objective de-risk"`.

Options for list:
  --json            print a JSON array instead of readable blocks
  --limit N         show only the last N reports

Options for prune:
  --before DATE     drop reports older than DATE: YYYY-MM-DD (midnight UTC) or
                    an RFC 3339 stamp, e.g. 2026-11-22T17:16:26Z
  --worker NAME     drop the reports filed by NAME
  --dry-run         print what would go and write nothing
  --json            print {"kept":K,"dropped":D,"path":"…"} instead

`--before` or `--worker` is required: a prune with no filter would empty the
box. The two filters narrow each other, so `--before 2026-11-22 --worker alice`
drops alice's reports from before the 22nd and keeps everyone else's. The
rewrite is atomic (the file keeps its mode) and the rotation file
feedback.jsonl.1 is never touched. Only the orchestrator prunes: a worker may
report, never erase what other projects filed.

The file is $XDG_DATA_HOME/multiplexeur/feedback.jsonl, or
~/.local/share/multiplexeur/feedback.jsonl. `mx feedback path` prints the exact
path and MX_FEEDBACK_FILE overrides it. This channel is always available, even
to workers with `--mx-tools none`.
"#;

const WORKER_SUBMIT_HELP: &str = r#"mx worker submit-result — report a result to your parent

Usage:
  mx worker submit-result [--ok|--fail] [--summary TEXT] [--files A,B]
                          [--blocked TEXT] [--artifact PATH] [--stdin]
  mx worker submit-result NAME ...        report about another worker (orchestrator)

Appends one line to the worker's outbox
(<dir>/sandbox/<name>/OUTBOX.jsonl) and sets the status: `--ok` (the default)
sets `done`, `--fail` sets `error`. The parent reads it with
`mx worker inbox NAME` (or the `read_worker` tool with `inbox: true`), which
returns each line exactly once.

A long write-up belongs in a file: pass its path with --artifact (repeatable) so the
line stays a short record your parent can read in one go.

Options:
  --ok, --fail         whether the work succeeded (default: --ok)
  --summary TEXT       what you did, in one line
  --files A,B          files you changed, comma separated
  --blocked TEXT       what stopped you, if anything
  --artifact PATH      pass the path of the long report here (repeatable); the
                       line stays one short record. The path is recorded as
                       given and not checked for existence
  --stdin              read --summary from standard input (multiline allowed)

The line is JSON: {"kind":"result","ok":true,"status":"done","summary":...,
"files":[...],"blocked":"","at":<epoch>[,"artifact":[...]]}. A newline in the
summary or blocked text is folded to a space, so --stdin collapses line breaks;
a newline inside an --artifact path is escaped, keeping the line single-line.
"artifact" is absent unless --artifact was given.

From inside a worker the name is optional: MX_AGENT (or MX_WORKER) is used.

This is the completion channel: every tool policy may run it, even
`--mx-tools none`, and it only writes the caller's own record. A worker that
cannot report can never settle, so a wait on it would block forever.
"#;

const WORKER_WAIT_HELP: &str = r#"mx worker wait [NAME...] [--objective NAME] [--parent NAME]
                [--idle|--no-idle] [--timeout SEC] — wait until workers finish

Usage:
  mx worker wait [NAME...] [--objective NAME] [--parent NAME] [--timeout SEC]

Waits for the named workers (all workers when none are named). A worker counts
as finished when its status is done/error/killed. With --idle, six seconds of
unchanged terminal output also ends the wait early, but an idle worker is still
reported as pending, never as finished: its status is still running. SEC
defaults to 45 and is capped at 120.

  --objective, -O NAME   wait for every worker of that objective, resolved on
                         each check, so a member spawned while you wait joins
                         the watch
  --parent NAME          wait for the direct children of that worker; an empty
                         string waits for the root workers
  --idle / --no-idle     allow or forbid the six-second idle rule

Every explicit scope - named workers, --objective or --parent - starts with
--no-idle: a quiet worker is usually one that is thinking, and reporting it as
finished while it is still running invites a second wave over live workers.
Pass --idle to get the idle rule back. A scope that matches no worker at all
is an error, not a quiet success.

A worker whose pane is alive and silent for three minutes, and whose tail
names a cause that will not recover, ends the wait and is reported under
errors: with its reason. It is never counted as finished, because its harness
is still running. The report line is
"finished: ... . pending: ... . errors: ... . statuses: ...".
"#;

const WORKER_RESTART_HELP: &str = r#"mx worker restart NAME [--fresh] [--sandbox P|none] [--mx-tools SPEC] [--model NAME]

Usage:
  mx worker restart NAME [--fresh] [--sandbox P|none] [--mx-tools SPEC] [--model NAME]

Restarts the worker's harness in the same session. An OMP worker resumes its
last conversation and a Prime worker resumes its session file; --fresh starts
a new conversation instead. Omitted options keep the recorded sandbox and tool
policy, as does the pinned model; `--sandbox none` lifts the sandbox and
`--mx-tools all` restores an unrestricted policy where the parent allows it.
`--model NAME` pins a new model (an empty value clears it) and needs a harness
with `model_args`. A child can never widen its parent's policy, so a request
that would do so fails before the worker is stopped. `--mx-tools none` gives
the worker no gated mx tools; it can still report its result and use the
feedback box.
"#;

const WORKER_KILL_HELP: &str = r#"mx worker kill NAME [--forget] [--force] — close a worker's session

Usage:
  mx worker kill NAME [--forget] [--force]

Closes the tmux session; the record stays listed until --forget removes it.
Children of the worker are closed with it. A Prime worker has its resident
session stopped first.

A caller running inside the target's own session - the worker itself, or a
descendant of it - is refused: the kill would end that session before it can
report, and the parent would wait out its timeout with no result. Finish with
`mx worker submit-result` or `mx worker status done` and let the parent close
the session. --force closes it anyway.
"#;

const WORKER_PRUNE_HELP: &str = r#"mx worker prune [--done] [--failed] [--forget] [--dry-run] [--parent NAME] — bulk-remove finished workers

Usage:
  mx worker prune [--done] [--failed] [--forget] [--dry-run] [--parent NAME]

Kills the tmux session and forgets the record of every selected worker in one
pass, the same kill+forget `mx worker kill NAME --forget` does, children
included. The selection is by status:

  (no flag)   done workers only (the safe default)
  --done      done workers (explicit; unions with --failed)
  --failed    error workers (a run that failed)
  --dry-run   list what would be removed, remove nothing
  --parent    only the subtree of NAME: its children, which kill takes with it
  --forget    accepted for symmetry with kill; prune forgets by default

Examples:
  mx worker prune --dry-run          preview the done workers
  mx worker prune                    remove every done worker
  mx worker prune --failed --forget  also clear the failed ones
"#;

const WORKER_APPROVE_HELP: &str = r#"mx worker approve|deny — decide a worker spawned with --approve

Usage:
  mx worker approve NAME
  mx worker deny NAME [REASON]

A worker spawned with `mx worker spawn --approve` (or under
general.default_approve = true) is recorded as `pending`: it shows up in
`mx worker list`, its harness has not started, and its inbox is untouched.

  approve   launches it, exactly as if the spawn had not asked. The parent,
            sandbox, tool policy and objective are the ones the request
            recorded, not the ones the approver's environment would imply.
  deny      leaves the record as `denied` with the reason in the log. Nothing
            is launched and nothing is deleted: the request is the audit trail.

`--approve-timeout SECS` on the spawn (or general.approve_timeout_secs) denies
a request nobody answers, so a forgotten approval cannot sit pending forever.

Examples:
  mx worker list --json | grep pending
  mx worker approve migrate
  mx worker deny migrate "wait for the freeze to lift"
"#;

const LOCK_HELP: &str = r#"mx lock — a named, N-token advisory lock

Usage:
  mx lock acquire NAME [--slots N] [--ttl D] [--wait D] [--owner NAME] [--json]
                       [-- CMD ...]
  mx lock status NAME [--json]
  mx lock release NAME --token ID

Acquire takes one of N tokens and holds it. The token is a flock on
.mx/locks/NAME/slot-I.lock, so a holder that dies releases it in the kernel:
there is no stale lock to break and no reaper to run.

  --slots N     how many tokens the lock has (default 1). Two compilations,
                two GPUs, N concurrent requests: the rest wait.
  --wait D      give up after D (30s, 15m, 500ms; a bare number is seconds)
                instead of waiting forever.
  --ttl D       hold for at most D, then leave on its own. This is the only
                way a holder that is wedged but alive stops blocking.
  --owner NAME  who holds it, for `status`. Defaults to $MX_WORKER, then cli.
  -- CMD ...    run CMD with the token held and release it when CMD exits;
                the exit code is mx's.

Without --ttl and without -- CMD, acquire parks until the process is killed.
That is the point: a token printed and dropped at exit would be free before
the caller started working.

Waiters are served in ticket order, oldest first. A waiter that dies leaves a
ticket, which is reaped on the next pass, so a crashed process cannot wedge
the queue.

Scope is the project: two projects do not share a lock, because they do not
share a root. A lock that must be machine-wide belongs in the resource itself.

Examples:
  mx lock acquire build --slots 2 --wait 30s -- ./heavy-build
  mx lock acquire gpu --owner "$MX_WORKER" --ttl 20m
  mx lock status gpu
"#;

pub(crate) const SANDBOX_HELP: &str = r#"mx sandbox — bubblewrap isolation profiles for workers

A sandbox profile is a [sandboxes.NAME] table in .mx/config.toml.
Select one per launch:

  mx worker spawn --name audit --sandbox strict --task "Read the config"

or apply it to every worker with general.default_sandbox. "mx worker spawn
--sandbox none" launches a single worker without isolation.

   mx sandbox test [NAME] [--json]   start a throwaway worker in every
                                     profile (or NAME) and report what the
                                     isolation actually does

  [sandboxes.strict]
  command = "bwrap"
  read_only = ["/"]
  writable = ["{dir}", "{home}/.codex"]
  network = true
  # network = "filtered"     # own namespace + egress allowlist
  # allow_domains = ["pypi.org", "files.pythonhosted.org"]
  # loopback = [8080]        # reach host 127.0.0.1 ports, one hole per port
  devices = true
  unshare_user = false
  unshare_cgroup = false
  mask_sockets = true
  protect_repo = true
  memory_mb = 2048        # cap RAM via cgroup v2 memory.max (best effort)
  extra_args = []

mx always mounts the worker's directory and this project's tmux socket
read-only, and .mx read-only. The tmux socket is a command channel, so a
writable bind of it would hand the worker the host's shell through the
orchestrator's panes. Two things under .mx stay writable: the caller's own
status channel, used by `mx worker status done` and merged by the host, and the
worker's own harness state directory (`omp/sessions/<session>`, the jcode socket
directory), created by mx and bound read-write after the read-only bind -
without it omp and jcode log EROFS on every write and omp never starts. A
worker's record (and its mx_tools policy) still cannot be edited from inside the
sandbox.
Placeholders: {dir}, {root}, {home}, {session}, {name}, {uid}, {runtime}.
A profile with network = false is checked before tmux starts, so a host that
forbids network namespaces fails the launch with an explicit message instead
of running unsandboxed. network = "filtered" gives the worker its own
namespace plus a veth pair and an nftables table that allow TCP:443 only to
the resolved addresses of allow_domains, plus DNS to the host resolver; a
connection to loopback, RFC1918 or link-local space is dropped. An empty
allow_domains behaves exactly like network = false. The filter needs `ip`,
`nft` and CAP_NET_ADMIN and is removed when the worker is killed.
An isolated network also isolates the worker from a provider that answers on
the host's 127.0.0.1: `loopback = [PORT, ...]` reopens exactly those ports, over
a unix socket mx binds into the sandbox (one host-side relay per port, no egress
added). Without it a local provider reads as `connection refused`, and the
worker now reports `health: "error"` instead of idling silently.
mx doctor reports the wrapper binary and the network probe for every profile.

Two protections are on by default. mask_sockets mounts over the host sockets
that hand out privileges (the systemd/D-Bus user bus, docker, podman,
containerd, the system bus): "systemd-run --user" otherwise runs a command on
the host, outside the sandbox. protect_repo keeps .git (hooks, config and a
worktree's .git file), .mx, .ssh, .aws, .config, .gnupg, .kube, .docker and
.env files read-only inside every writable directory, and masks sockets found
there, so a worker cannot leave a hook or a config for the next command the
user runs there, reach the user's credentials, or talk to a service that
listens in the repository. Masking only touches paths that exist: bubblewrap
creates a missing mount point and leaves it behind on the host.

devices mounts bubblewrap's private /dev and a private /proc after the
recursive read-only bind (mounts are applied in order; mounted earlier they
are replaced by the host's). unshare_user adds --unshare-user
--disable-userns so a worker cannot build a user namespace inside the
sandbox; it is off by default because it also stops bubblewrap itself from
running inside the sandbox, and some harnesses wrap their own commands.
unshare_cgroup adds --unshare-cgroup-try. --new-session stays off: it closes
TIOCSTI but also removes /dev/tty, which harnesses need.

memory_mb caps the worker's resident memory through the host's cgroup v2
`memory.max` (value is mebibytes; 1 GB = 1024), so parallel workers cannot
exhaust RAM and push the box into swap. mx creates a per-project cgroup under
the cgroup v2 root (/sys/fs/cgroup, or $MX_CGROUP_ROOT), writes memory.max and
moves the worker's pid into it once the session runs; the cap covers the
harness and every child it spawns. It is best effort: a host without a writable
cgroup v2 hierarchy logs a warning and runs the worker unlimited rather than
failing the launch, and the cgroup is removed when the worker is killed.

Not implemented yet: --deadline/--warn-at, mx worker spawn --brief, and purging
a worker's files (mx worker rm --purge).
mx sandbox test and "mx doctor" are the checks that exist today.
"#;

const INIT_HELP: &str = r#"mx init — write .mx/config.toml and .mx/ORCHESTRATOR.md

An existing valid config is kept. If the file no longer parses, mx saves a
config.toml.invalid backup and writes a fresh one.
"#;

const INSTALL_HELP: &str = r#"mx install claude|codex|prime|pi|omp|freepi|freebuff|fx|jcode|opencode|unharnessed

Writes mx's wiring into that harness's own configuration, so mx works outside
a worker launched by mx: a project .mcp.json for Claude, CODEX_HOME/config.toml
for Codex, the user-level settings.json for Prime, .pi/ for Pi, .pi/mcp.json
plus a free-pi trust entry for free-pi, .agents/mcp.json for Freebuff,
.omp/extensions/ for OMP, the user-level mcp.json for fx, .jcode/mcp.json
for Jcode, opencode.json for OpenCode and .unharnessed/settings.json for
Unharnessed.
"#;

const DOCTOR_HELP: &str = r#"mx doctor — check tmux, harness binaries, login state, host memory, sandbox wrappers and worker state
"#;

const LOG_HELP: &str = r#"mx log — read the project diagnostics log

Usage:
  mx log [--lines N] [--json] [--path]

Every failure mx reports — a command that exits non-zero, a warning from a
spawn or an inbox read, a dashboard action that did not stick, an MCP tool
error — is appended to .mx/mx.log, one line per event:

  2026-11-15T14:57:06Z pid=4242 v=0.1.0 cmd=worker spawn error spawn tmux ...

The file rotates to mx.log.1 at 1 MiB, so the newest problems are always the
ones present. The log is written only when .mx already exists.

  --lines N (default 40)  how many trailing entries to print
  --json                  {"path": ..., "lines": [...]}
  --path                  print the log file path only
"#;

const HISTORY_HELP: &str = r#"mx history — the global audit trail

Usage:
  mx history [--lines N] [--json] [--path]

Every mx invocation appends a `call` line to ~/.mx/history.log and a
matching `exit` line with the exit code and duration; every error mx reports is
mirrored there too. Unlike `mx log` (per project), this is one cross-project
trail, so it answers even outside a project and with a broken config.

  2026-11-15T14:57:06Z pid=4242 call worker spawn --name lead --task ...
  2026-11-15T14:57:07Z pid=4242 exit code=0 ms=812

  --lines N (default 40)  how many trailing entries to print
  --json                  {"path": ..., "lines": [...]}
  --path                  print the history file path only
"#;

const CONFIG_HELP: &str = r#"mx config — show the project root, the config files and every harness

Prints the project root, the project and global config.toml paths, the default
harness and session prefix, then one row per configured harness with its
label, whether its command is installed and that command.
"#;

const MODELS_HELP: &str = r#"mx models — list the models a harness offers

Usage:
  mx models [HARNESS] [--json]

Prints the model names for HARNESS (default: general.default_harness), one per
line. The list comes from the harness's models_command when configured, else
from its static models list in .mx/config.toml:

  [harnesses.claude]
  model_args = ["--model", "{model}"]      # how to pin a model at spawn
  models = ["sonnet", "opus", "haiku"]     # static names for mx models
  models_command = ["some-cli", "models"]  # or ask the harness itself
  models_json_key = "selector"             # when that command prints JSON
  models_column = 2                         # ... or the name's column in a table
  models_skip_lines = 1                     # table header rows to drop first
  enabled = false                          # hide the harness on this machine

models_json_key collects that object key from the command's JSON output, in
document order (OMP: `omp models --json`). `enabled = false` removes a harness
from spawn, restart, `mx models` and `mx doctor` without editing built-ins.
models_column reads that 1-based whitespace-separated field from each line, and
models_skip_lines drops that many leading lines (a header row). Both are
ignored when models_json_key is set.
Pin a model with `mx worker spawn --model NAME`; a harness without model_args
refuses the flag instead of ignoring it.
"#;

const RESTORE_HELP: &str = r#"mx restore — recreate workers whose tmux session vanished

Sessions that are still alive are left untouched, and done/killed records are
skipped. Parents are restored before their children, so the dashboard tree is
rebuilt in order. Set general.restore_on_start to run it with the dashboard.
"#;

pub(crate) const MCP_HELP: &str = r#"mx mcp — mx's MCP server and its wiring

Usage:
  mx mcp          run the MCP server on stdio (harnesses start this themselves)
  mx mcp install  prepare the MCP wiring for every configured harness

The tools are spawn_worker, spawn_team, wait_workers, list_workers,
list_models, read_worker, message_worker, message_parent, message_children,
message_objective and set_worker_status. report_feedback is always available,
even under a restricted tool policy.
spawn_worker accepts name, task, harness, model, directory, sandbox, mx_tools
and objective; list_models returns the model names a harness offers, so an
worker can pick one before spawning. spawn_team accepts the same spec-level
arguments plus a workers array and starts the whole team in one call;
max_in_flight and memory_budget_mb stream it instead of starting everyone at
once, and a member may declare its own memory_mb.
read_worker takes inbox: true to read a worker's reports instead of its
terminal, and wait_workers takes an objective or a parent to join a whole
group.
"#;

const MASTER_HELP: &str = r#"mx master — browse every project's workers

The global state store (~/.mx/projects) holds every project's workers, so one
screen can list them all. Select a project and press enter to open its
dashboard, or select a worker to jump into its session.

Usage:
  mx master                 interactive browser (arrows/j/k, enter, q)
  mx master --list          plain text, one project per block
  mx master --json          one JSON array of {root, workers:[...]}

Keys:
  up/down, k/j   move the selection
  enter          open the selected project dashboard or worker session
  r              rescan the store
  q, esc         quit
"#;

const DASHBOARD_HELP: &str = r#"mx — the worker dashboard

j/k move, enter attaches to a session, / filters the list by name, harness,
status or task, enter applies the filter and esc clears it, ? shows the keys,
n creates a worker, r restarts, d marks done, p pauses, x closes the session
(history stays listed), X deletes the record permanently, q quits. The preview
keeps the whole capture: pgup/pgdn scroll it a page and home/end jump to the
oldest line and back to the live tail. L opens .mx/mx.log, the
dashboard's own log, with the same scroll keys; L, esc or q closes it. It
refreshes every two seconds.
"#;

const BACK_HELP: &str = r#"mx back — return to the orchestrator session

Usage:
  mx back [SESSION]

Inside a worker, mx back switches to general.orchestrator_session (or the
MX_ORCHESTRATOR the worker was launched with). The tmux return key does the
same.
"#;

/// Page for `mx orchestrator-prompt`. Its alias `prompt` had none, so
/// `mx help prompt` printed the generic overview while `mx prompt --help`
/// silently ran the command and dumped the notes instead of answering.
const ORCHESTRATOR_PROMPT_HELP: &str = r#"mx orchestrator-prompt — print notes meant for the orchestrator

Usage:
  mx orchestrator-prompt
  mx prompt                  alias

Prints the delegation notes mx would give your orchestrator session: how to
spawn workers, how to read them back, where to find the supervision playbook
(`mx orchestrator-skill`), and what the dashboard shows. `mx init` writes the
same text to .mx/ORCHESTRATOR.md.
"#;

/// Page for `mx orchestrator-skill`. Unlike a harness skill, this text ships
/// inside the binary: Claude, Codex, Prime, Pi, OMP, free-pi and Freebuff agents
/// all read the same playbook from the same command.
pub(crate) const ORCHESTRATOR_SKILL_HELP: &str = r#"mx orchestrator-skill — print the orchestrator supervision playbook

Usage:
  mx orchestrator-skill
  mx orchestrator-skill --checklist
  mx supervision                     alias

Prints the playbook for supervising mx workers: one concern per worker,
shallow lead hierarchy, least privilege at spawn, wait_workers instead of
polling, steering with messages and results read from the inbox. The text is
compiled into mx, so it is available in every harness and every project,
with no harness-specific skill file to install. `--checklist` prints the
deeper reference (delegation, failure recovery, anti-patterns).

OpenCode also advertises the same text as the `orchestrator-supervision`
skill, which loads it into the conversation automatically.
"#;

/// Map a command path to its help page. "None" means the path is not a
/// command mx knows, and the caller falls back to the generic overview.
pub(crate) fn command_help(path: &[&str]) -> Option<String> {
    let first = path.first().copied()?;
    let second = path.get(1).copied();
    let page = match (first, second) {
        ("worker" | "workers", Some("spawn" | "new" | "start")) => WORKER_SPAWN_HELP,
        ("worker" | "workers", Some("spawn-team" | "spawn_team" | "team")) => {
            WORKER_SPAWN_TEAM_HELP
        }
        ("worker" | "workers", Some("list" | "ls")) => WORKER_LIST_HELP,
        ("worker" | "workers", Some("children")) => WORKER_CHILDREN_HELP,
        ("worker" | "workers", Some("open" | "attach" | "go")) => WORKER_OPEN_HELP,
        ("worker" | "workers", Some("send" | "message")) => WORKER_SEND_HELP,
        ("worker" | "workers", Some("capture" | "tail" | "read")) => WORKER_CAPTURE_HELP,
        ("worker" | "workers", Some("inbox")) => WORKER_INBOX_HELP,
        ("worker" | "workers", Some("messages")) => WORKER_MESSAGES_HELP,
        ("worker" | "workers", Some("broadcast")) => WORKER_BROADCAST_HELP,
        ("worker" | "workers", Some("status")) => WORKER_STATUS_HELP,
        ("worker" | "workers", Some("submit-result" | "submit_result" | "submit")) => {
            WORKER_SUBMIT_HELP
        }
        ("worker" | "workers", Some("wait")) => WORKER_WAIT_HELP,
        ("worker" | "workers", Some("restart")) => WORKER_RESTART_HELP,
        ("worker" | "workers", Some("kill" | "rm" | "delete")) => WORKER_KILL_HELP,
        ("worker" | "workers", Some("prune")) => WORKER_PRUNE_HELP,
        ("worker" | "workers", Some("approve")) => WORKER_APPROVE_HELP,
        ("worker" | "workers", Some("deny")) => WORKER_APPROVE_HELP,
        ("worker" | "workers", _) => WORKER_HELP,
        ("sandbox", _) => SANDBOX_HELP,
        ("objective" | "objectives", _) => OBJECTIVE_HELP,
        ("feedback" | "feedbacks", _) => FEEDBACK_HELP,
        ("lock", _) => LOCK_HELP,
        ("spawn" | "new", _) => WORKER_SPAWN_HELP,
        ("list" | "ls", _) => WORKER_LIST_HELP,
        ("open" | "attach" | "go", _) => WORKER_OPEN_HELP,
        ("send", _) => WORKER_SEND_HELP,
        ("capture" | "tail", _) => WORKER_CAPTURE_HELP,
        ("read", _) => WORKER_CAPTURE_HELP,
        ("message", _) => WORKER_SEND_HELP,
        ("status", _) => WORKER_STATUS_HELP,
        ("wait", _) => WORKER_WAIT_HELP,
        ("restart", _) => WORKER_RESTART_HELP,
        ("kill" | "rm" | "delete", _) => WORKER_KILL_HELP,
        ("init", _) => INIT_HELP,
        ("log" | "logs", _) => LOG_HELP,
        ("history", _) => HISTORY_HELP,
        ("install", _) => INSTALL_HELP,
        ("doctor", _) => DOCTOR_HELP,
        ("config", _) => CONFIG_HELP,
        ("restore", _) => RESTORE_HELP,
        ("models", _) => MODELS_HELP,
        ("mcp", _) => MCP_HELP,
        ("tui" | "dashboard", _) => DASHBOARD_HELP,
        ("master", _) => MASTER_HELP,
        ("back" | "home", _) => BACK_HELP,
        ("orchestrator-prompt" | "prompt", _) => ORCHESTRATOR_PROMPT_HELP,
        ("orchestrator-skill" | "supervision", _) => ORCHESTRATOR_SKILL_HELP,
        _ => return None,
    };
    Some(page.to_string())
}

pub(crate) fn command_path(args: &[String]) -> Vec<&str> {
    args.iter().map(String::as_str).collect()
}

/// `mx mcp` consumes only `--self NAME` and `--parent NAME`; anything else is a
/// typo, and starting a stdio server for `mx mcp installl` would look like a
/// success while doing nothing.
pub(crate) fn unknown_mcp_arg(tail: &[String]) -> Option<String> {
    let mut i = 0;
    while i < tail.len() {
        match tail[i].as_str() {
            "--self" | "--parent" => i += 2,
            _ => return Some(tail[i].clone()),
        }
    }
    None
}

/// Explain the subcommands agents expect from the broader mx specification.
/// Answering "unknown subcommand" alone reads like a typo; naming the feature
/// as not-yet-implemented is what stops a source dive.
pub(crate) fn unimplemented_worker_hint(sub: &str) -> &'static str {
    match sub {
        "purge" | "rm-files" => "\n\n  not implemented; mx worker kill only closes the session",
        "test" => "\n\n  not implemented; check a profile with mx sandbox test PROFILE",
        _ => "",
    }
}

/// "mx COMMAND --help" is how an agent learns the real option list. Answering
/// with the generic index instead is what sent agents into mx's source tree.
/// "mx help COMMAND" is handled separately, at the top of run().
pub(crate) fn help_request(args: &[String]) -> Option<String> {
    let flag = args.iter().position(|a| a == "--help" || a == "-h")?;
    match args[..flag].len() {
        // "mx --root DIR --help": the flag is the whole request.
        0 => Some(HELP.to_string()),
        // The flag must sit directly after a command path. Past that it is
        // payload text: "mx worker send NAME --help" is a message, not a query.
        1 | 2 => command_help(&command_path(&args[..flag])),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::HELP;

    /// The index is the only discovery surface before config loads. A command
    /// that dispatch answers but the index omits is invisible to an agent, so
    /// pin every primary command here.
    #[test]
    fn the_index_names_every_command() {
        for needle in [
            "mx init",
            "mx worker list",
            "mx worker children",
            "mx worker spawn",
            "mx worker spawn-team",
            "mx worker open",
            "mx worker send",
            "mx worker capture",
            "mx worker inbox",
            "mx worker messages",
            "mx worker broadcast",
            "mx worker status",
            "mx worker submit-result",
            "mx worker wait",
            "mx worker restart",
            "mx worker kill",
            "mx worker approve",
            "mx worker deny",
            "mx lock acquire",
            "mx lock status",
            "mx objective",
            "mx feedback",
            "mx back",
            "mx master",
            "mx doctor",
            "mx log",
            "mx config",
            "mx mcp",
            "mx install",
            "mx restore",
            "mx sandbox",
            "mx orchestrator-prompt",
            "mx orchestrator-skill",
            "mx models",
        ] {
            assert!(HELP.contains(needle), "HELP index lost `{needle}`");
        }
    }
}
