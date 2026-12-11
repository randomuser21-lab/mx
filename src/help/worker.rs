//! Static help pages for the `mx worker` subcommands other than spawn (those
//! live in [`super::spawn`]).

/// Worker overview, printed for "mx worker --help" and whenever a help flag
/// appears in a payload position where a precise page cannot be inferred.
pub(crate) const WORKER_HELP: &str = r#"mx worker — manage workers in their own tmux sessions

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
  mx worker submit-result [--ok|--fail|--error] ...  record a result and set the status
  mx worker wait [NAME...] [--objective NAME] [--parent NAME]
                                             wait for workers to finish
  mx worker restart NAME [--fresh] [--mx-tools ...]
                                             [--model N]  restart; OMP resumes
  mx worker kill NAME [--forget] [--force]   close it; --forget drops the record
  mx worker prune [--done] [--failed] [--forget] [--dry-run] [--yes]
                                             bulk-remove finished workers
  mx worker approve NAME                     start a worker spawned with --approve
  mx worker deny NAME [REASON]               refuse one; the record stays as `denied`

Run "mx worker <subcommand> --help" for one command's options.
"#;

const WORKER_LIST_HELP: &str = r#"mx worker list — list workers in this project

Usage:
  mx worker list [--json] [--objective NAME]

Without --json: one line per worker (name, harness, status, age, task).
With --json: an array with every field per worker: name, harness, task, dir,
session, created, updated, status, orchestrator, parent, depth, socket,
mx_tools, has_outbox, objective, model, health, idle and last_output_secs. --objective keeps only the workers of that
team.

health is "ok", "stalled" (the pane is alive but its harness has not written
for three minutes), "error" (the pane's tail names a cause that will not
recover: a 404 naming a model, an unreachable provider, a read-only mount, an
exhausted quota) or "unknown" (nothing has looked at tmux yet).
last_output_secs is how long ago the pane last wrote, or null. health never
changes status: a wedged harness still reads "running".
"#;

const WORKER_CHILDREN_HELP: &str = r"mx worker children [NAME] — list the workers below a parent

Usage:
  mx worker children [NAME] [--json] [--depth N]

Prints the workers whose parent is this session (MX_AGENT, or MX_WORKER), or the
worker NAME when one is given.
--depth N walks N parent hops down, so --depth 2 includes grandchildren;
1 is the direct children and the default.

--json prints the same records as `mx worker list --json`. This is the read
behind the message_children tool, and it is gated as message_children.
";

const WORKER_OPEN_HELP: &str = r#"mx worker open NAME — attach to the worker's tmux session

Usage:
  mx worker open NAME

Use "mx back" inside a worker to return to the orchestrator session.
"#;

const WORKER_SEND_HELP: &str = r"mx worker send NAME TEXT — type a message into a worker

Usage:
  mx worker send NAME TEXT

TEXT is sent as keys followed by enter, so it can answer a harness that is
waiting on a prompt. Sends to one pane are serialised by a per-pane lock
and addressed to the located pane incarnation (pane_id), re-verified before
typing and after the composer check; a lock failure is an error with nothing
sent, and an incarnation change is an error rather than a delivery to the
successor pane. If the text is still parked in the composer after a
re-submit, the send errors as not confirmed delivered (it may still be
sitting there) instead of reporting success.
";

const WORKER_CAPTURE_HELP: &str = r"mx worker capture NAME [--lines N] [--json] — read a worker's terminal

Usage:
  mx worker capture NAME [--lines N] [--json]

--lines N (default 80) limits how much scrollback is read. The capture still
works after the harness exits: remain-on-exit keeps the final output visible.
--json returns name, session, status and output.
";

const WORKER_INBOX_HELP: &str = r#"mx worker inbox — read what a worker wrote to its outbox

Usage:
  mx worker inbox [NAME] [--all] [--json] [--since CURSOR] [--reset]

A worker appends one JSON value per line to its
<dir>/sandbox/<name>/OUTBOX.jsonl. The inbox returns the complete lines that
appeared since this reader's last committed read. The cursor is keyed by
(emitting worker, reader): the legacy (orchestrator) reader keeps
.mx/workers/<stem>.inbox.cursor, a named resolved-caller reader gets
.mx/workers/<stem>.inbox.<reader-stem>.cursor, so two parents reading the
same worker advance independently. Delivery is at-least-once, never
exactly-once: the cursor is committed only after the lines are printed and
flushed, so a crash between delivery and commit replays those lines on the
next read by the same reader.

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
This reads that log back. The cursor discipline is the inbox's, per reader
and at-least-once: a plain read advances this reader's stored position
(.mx/workers/<stem>.messages.cursor for the legacy reader,
.mx/workers/<stem>.messages.<reader-stem>.cursor for a named one) only
after delivery, so a crash between delivery and commit replays the lines
for the same reader; --since replays from a cursor without consuming,
--reset starts over.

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
--parent addresses every live direct child of that worker. Give one scope:
on this CLI, if both are given --objective wins; the MCP `message_objective`
tool instead refuses `objective` and `parent` together. There is no `-O`
alias on this verb (unlike `wait`, `list` and `spawn`): `-O` in option
position is refused as an unknown option. The caller and its ancestors are never targets (run
from a worker, its whole caller chain is excluded; the orchestrator's
plain CLI, with no resolved caller name, excludes nothing). A scope that
matches nothing is an error, matching wait_workers. Dead workers are
reported as "NAME: not running" in the Failed list instead of being
skipped. A lock failure, an incarnation change, or a text still parked in
the composer after re-submit likewise lands in Failed:, not Delivered:.
The per-worker sends run concurrently (at most 8 at a time), so a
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

This sets a status and nothing else. The new status is affirmed only once
the persisted record carries it: when the call could only queue the report
in the status channel, the output says "queued" until the host merge lands.
To report a result your parent can read back, use `mx worker submit-result`
instead: it records the status and appends
one structured line to your outbox.

`killed` is not a status you can write: it is the record of a closed tmux
session, so use `mx worker kill NAME`.

Inside a worker a one-word argument is the self-write shorthand, so a worker
literally named `done` cannot be read as `mx worker status done`: use
`mx worker list --json` for that one.
"#;

const WORKER_SUBMIT_HELP: &str = r#"mx worker submit-result — report a result to your parent

Usage:
  mx worker submit-result [--ok|--fail|--error] [--summary TEXT] [--files A,B]
                          [--blocked TEXT] [--artifact PATH] [--stdin]
  mx worker submit_result ...             alias of submit-result
  mx worker submit ...                    alias of submit-result
  mx worker submit-result NAME ...        report about another worker (orchestrator)

Appends one line to the worker's outbox
(<dir>/sandbox/<name>/OUTBOX.jsonl) and sets the status: `--ok` (the default)
sets `done`, `--fail` (or its alias `--error`) sets `error`. The parent reads it with
`mx worker inbox NAME` (or the `read_worker` tool with `inbox: true`), whose
cursor is per reader and at-least-once: a crash between delivery and commit
replays a line for the same reader instead of losing it.

A long write-up belongs in a file: pass its path with --artifact (repeatable) so the
line stays a short record your parent can read in one go.

Options:
  --ok, --fail, --error
                       whether the work succeeded (default: --ok); --error is
                       an alias of --fail. The boolean forms --ok=true|false
                       and --fail=true|false are accepted too (only true or
                       false, any case; --fail=false means the work succeeded)
  --summary TEXT       what you did, in one line
  --files A,B          files you changed, comma separated
  --blocked TEXT       what stopped you, if anything
  --artifact PATH      pass the path of the long report here (repeatable), or
                       --artifact=PATH; the line stays one short record. The
                       path is trimmed, must not be empty or longer than 512
                       bytes, and is recorded as given (not checked to exist)
  --stdin              read --summary from standard input (multiline allowed)

The line is JSON: {"kind":"result","ok":true,"status":"done","summary":...,
"files":[...],"blocked":"","at":<epoch>[,"artifact":[...]]}. A newline in the
summary or blocked text is folded to a space, so --stdin collapses line breaks;
a newline inside an --artifact path is escaped, keeping the line single-line.
"artifact" is absent unless --artifact was given.

From inside a worker the name is optional: the resolved caller is used
(pane tty first; MX_AGENT/MX_WORKER only for a process with no controlling
tty whose claimed name a record backs).

This is the completion channel: every tool policy may run it, even
`--mx-tools none`, provided the caller resolves to a record-backed worker,
and it only writes that worker's own record (the orchestrator may name a
worker). A pane, or an env claim, with no record behind it is refused. A
worker that cannot report can never settle, so a wait on it would block
forever.

Exit code: 0 when the recorded result is --ok (the default), 1 when it is
--fail/--error. The transition is gated before the append, so a refused
submit leaves no orphan outbox line; otherwise the line is written first
either way, and the status is affirmed only once the persisted record
carries it (a channel-queued report is printed as "queued"). The exit
code reports the task outcome, so a caller branching on $? never reads a
failed task as a success.
"#;

const WORKER_WAIT_HELP: &str = r#"mx worker wait [NAME...] [--objective NAME] [--parent NAME]
                [--idle|--no-idle] [--timeout SEC] — wait until workers finish

Usage:
  mx worker wait [NAME...] [--objective NAME] [--parent NAME] [--timeout SEC]

Waits for the named workers (all workers when none are named). A worker counts
as finished when its status is done/error/killed. With --idle, six seconds of
unchanged terminal output also ends the wait early, but an idle worker is still
reported as pending, never as finished: its status is still running. SEC
is a whole number of seconds (no suffixes), defaults to 45, and is clamped
to 1..120.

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

A worker seen during the wait that is no longer there at the end -- or
that came back under a different incarnation (a restart under the same
name) -- is named under disappeared: ...: a vanished worker is reported,
never silently dropped from the verdict.

Exit code: 0 when the wait completed -- every selected worker finished, or
it ended early under your own rule (--idle settle, or a wedged pane under
errors:). 1 when the timeout was reached with work still unfinished
(pending or pending_approval is not none), when a seen worker disappeared,
and 1 on an error such as an unknown name or an empty scope.
"#;

const WORKER_RESTART_HELP: &str = r"mx worker restart NAME [--fresh] [--mx-tools SPEC] [--model NAME]

Usage:
  mx worker restart NAME [--fresh] [--mx-tools SPEC] [--model NAME]

Restarts the worker's harness in the same session. An OMP worker resumes its
last conversation; --fresh starts a new conversation instead. Omitted options
keep the recorded tool policy, as
does the pinned model; `--mx-tools all` restores an unrestricted policy where
the parent allows it.
`--model NAME` pins a new model (an empty value clears it) and needs a harness
with `model_args`. A child can never widen its parent's policy, so a request
that would do so fails before the worker is stopped. `--mx-tools none` gives
the worker no gated mx tools; it can still report its result and use the
feedback box.
";

const WORKER_KILL_HELP: &str = r"mx worker kill NAME [--forget] [--force] — close a worker's session

Usage:
  mx worker kill NAME [--forget] [--force]

Closes the tmux session; the record stays listed until --forget removes it.
Children of the worker are closed with it.

A caller running inside the target's own session - the worker itself, or a
descendant of it - is refused: the kill would end that session before it can
report, and the parent would wait out its timeout with no result. Finish with
`mx worker submit-result` or `mx worker status done` and let the parent close
the session. --force closes it anyway.
";

const WORKER_PRUNE_HELP: &str = r"mx worker prune [--done] [--failed] [--forget] [--dry-run] [--yes] [--parent NAME] — bulk-remove finished workers

Usage:
  mx worker prune [--done] [--failed] [--forget] [--dry-run] [--yes] [--parent NAME]

Kills the tmux session and forgets the record of every selected worker in one
pass, the same kill+forget `mx worker kill NAME --forget` does, children
included. The selection is by status:

  (no flag)   done workers only (the safe default)
  --done      done workers (explicit; unions with --failed)
  --failed    error workers (a run that failed)
  --dry-run   list what would be removed, remove nothing
  --yes       remove the selected workers; required unless --dry-run
  --parent    only the subtree of NAME: its children, which kill takes with it
  --forget    accepted for symmetry with kill; prune forgets by default

Without --yes and without --dry-run, prune refuses and removes nothing.

Examples:
  mx worker prune --dry-run          preview the done workers
  mx worker prune --yes              remove every done worker
  mx worker prune --failed --forget --yes  also clear the failed ones
";

const WORKER_APPROVE_HELP: &str = r#"mx worker approve|deny — decide a worker spawned with --approve

Usage:
  mx worker approve NAME
  mx worker deny NAME [REASON]
  mx worker deny (--name NAME | -n NAME) [--reason TEXT]

A worker spawned with `mx worker spawn --approve` (or under
general.default_approve = true) is recorded as `pending`: it shows up in
`mx worker list`, its harness has not started, and its inbox is untouched.

  approve   launches it, exactly as if the spawn had not asked. The parent,
            tool policy and objective are the ones the request
            recorded, not the ones the approver's environment would imply.
  deny      leaves the record as `denied` with the reason in the log. Nothing
            is launched and nothing is deleted: the request is the audit trail.
            --name NAME (or -n NAME) and --reason TEXT replace the positional
            NAME and REASON.

`--approve-timeout SECS` on the spawn (or general.approve_timeout_secs) denies
a request nobody answers, so a forgotten approval cannot sit pending forever.

Examples:
  mx worker list --json | grep pending
  mx worker approve migrate
  mx worker deny migrate "wait for the freeze to lift"
"#;

/// One worker subcommand's aliases and the page it prints, consumed by the
/// lookup table in [`super`]. Both the `mx worker` form and the top-level
/// alias read this single table, so adding a subcommand is one edit.
pub(crate) struct WorkerSub {
    pub(crate) worker: &'static [&'static str],
    pub(crate) top: super::TopAliases,
    pub(crate) page: &'static str,
}

/// The worker subcommand table. `worker` names the subcommand and its aliases;
/// `top` says which of those also work as a bare `mx <alias>`; `page` is the
/// help text.
pub(crate) const WORKER_SUBS: &[WorkerSub] = &[
    WorkerSub {
        worker: &["spawn", "new", "start"],
        top: super::TopAliases::Only(&["spawn", "new"]),
        page: super::spawn::WORKER_SPAWN_HELP,
    },
    WorkerSub {
        worker: &["spawn-team", "spawn_team", "team"],
        top: super::TopAliases::No,
        page: super::spawn::WORKER_SPAWN_TEAM_HELP,
    },
    WorkerSub {
        worker: &["list", "ls"],
        top: super::TopAliases::Same,
        page: WORKER_LIST_HELP,
    },
    WorkerSub {
        worker: &["children"],
        top: super::TopAliases::No,
        page: WORKER_CHILDREN_HELP,
    },
    WorkerSub {
        worker: &["open", "attach", "go"],
        top: super::TopAliases::Same,
        page: WORKER_OPEN_HELP,
    },
    WorkerSub {
        worker: &["send", "message"],
        top: super::TopAliases::Same,
        page: WORKER_SEND_HELP,
    },
    WorkerSub {
        worker: &["capture", "tail", "read"],
        top: super::TopAliases::Same,
        page: WORKER_CAPTURE_HELP,
    },
    WorkerSub {
        worker: &["inbox"],
        top: super::TopAliases::No,
        page: WORKER_INBOX_HELP,
    },
    WorkerSub {
        worker: &["messages"],
        top: super::TopAliases::No,
        page: WORKER_MESSAGES_HELP,
    },
    WorkerSub {
        worker: &["broadcast"],
        top: super::TopAliases::No,
        page: WORKER_BROADCAST_HELP,
    },
    WorkerSub {
        worker: &["status"],
        top: super::TopAliases::Same,
        page: WORKER_STATUS_HELP,
    },
    WorkerSub {
        worker: &["submit-result", "submit_result", "submit"],
        top: super::TopAliases::No,
        page: WORKER_SUBMIT_HELP,
    },
    WorkerSub {
        worker: &["wait"],
        top: super::TopAliases::Same,
        page: WORKER_WAIT_HELP,
    },
    WorkerSub {
        worker: &["restart"],
        top: super::TopAliases::Same,
        page: WORKER_RESTART_HELP,
    },
    WorkerSub {
        worker: &["kill", "rm", "delete"],
        top: super::TopAliases::Same,
        page: WORKER_KILL_HELP,
    },
    WorkerSub {
        worker: &["prune"],
        top: super::TopAliases::No,
        page: WORKER_PRUNE_HELP,
    },
    WorkerSub {
        worker: &["approve"],
        top: super::TopAliases::No,
        page: WORKER_APPROVE_HELP,
    },
    WorkerSub {
        worker: &["deny"],
        top: super::TopAliases::No,
        page: WORKER_APPROVE_HELP,
    },
];
