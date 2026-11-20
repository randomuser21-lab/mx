mod config;
mod feed;
mod feedback;
mod harness;
mod inbox;
mod log;
mod mcp;
mod mcpconfig;
mod messages;
mod objective;
mod policy;
mod prime;
mod registry;
mod sandbox;
mod term;
mod tmux;
mod tui;
mod util;
mod worker;

use crate::config::{Config, NetworkMode};
use crate::registry::Worker;
use crate::term::{KeyParser, Terminal};
use crate::tmux::Tmux;
use crate::tui::{Action, App, Screen};
use crate::util::{
    ensure_dir, first_token, human_age, now_secs, project_config_path, project_state_dir,
    sanitize_terminal_text, shorten_path, which,
};
use crate::worker::SpawnRequest;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const HELP: &str = r#"mx — workers in isolated harness sessions

Usage:
  mx                         open the worker dashboard
  mx init                    create .multiplexeur/config.toml
  mx worker list [--json]    list workers and their sessions
  mx worker spawn --name NAME [--harness H] [--task TEXT] [-d DIR]
                    [--sandbox PROFILE] [--mx-tools all|parent-only|none|LIST]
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
  mx worker status NAME STATE  running|waiting|done|error|paused|killed
  mx worker status done     (from a worker: uses MX_AGENT)
  mx worker submit-result [--ok|--fail] [--summary TEXT]
                             record a result and set the status
  mx objective list|show|write|rm  the shared goal a team answers to
  mx feedback report --feedback TEXT [--context TEXT]
                              save an agent's problem report to the machine
  mx feedback list [--json] [--limit N]  read the machine-wide feedback box
  mx feedback path            print where the feedback box lives
  mx worker wait [NAME...] [--objective NAME]  wait until they finish
  mx worker restart NAME [--fresh] [--sandbox P|none] [--mx-tools ...]
                             restart; OMP resumes unless --fresh
  mx worker kill NAME [--forget]  close it; --forget deletes the record
  mx back                    return to the orchestrator session
  mx doctor                  check tmux, harness commands and config
  mx log [--lines N]         read the project diagnostics log
  mx config                  show the project root, config files and harnesses
  mx mcp                     run the MCP server on stdio (used by harnesses)
  mx mcp install             prepare native MCP wiring for each harness
  mx install claude|codex|prime|pi|omp|freepi|freebuff
                                        install mx into the harness's own config
  mx restore                 recreate workers lost to a reboot
  mx sandbox --help          explain [sandboxes.NAME] isolation profiles
  mx orchestrator-prompt     print notes meant for the orchestrator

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
  mx worker children [--json] [--depth N]     list this worker's children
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
  mx worker status NAME STATE                running|waiting|done|error|paused|killed
  mx worker submit-result [--ok|--fail] ...  record a result and set the status
  mx worker wait [NAME...] [--objective NAME] [--parent NAME]
                                             wait for workers to finish
  mx worker restart NAME [--fresh] [--sandbox P|none] [--mx-tools ...]
                                             restart; OMP and Prime resume
  mx worker kill NAME [--forget]             close it; --forget drops the record

Run "mx worker <subcommand> --help" for one command's options.
"#;

/// The page an agent reads before spawning. It must list every option the
/// parser accepts: the generic index here is what sent agents into mx's
/// source tree to find out whether a flag exists.
const WORKER_SPAWN_HELP: &str = r#"mx worker spawn — start a worker in its own tmux session

Usage:
  mx worker spawn --name NAME [--harness HARNESS] [--task TEXT] [-d DIR]
                  [--sandbox PROFILE] [--mx-tools all|parent-only|none|LIST]
                  [--objective NAME] [--open]

Options:
  --name, -n NAME      worker name, unique in this project (max 48 characters)
  --harness, -H NAME   configured harness name; defaults to
                       general.default_harness. Built-ins are claude, codex,
                       prime, pi, omp, freepi and freebuff; "mx config" lists
                       what is configured.
  --task, -t TEXT      the work to do; also accepted as the first free
                       argument. Empty opens the harness interactively.
  --dir, -d DIR        working directory (default: the project root)
  --sandbox, -S NAME   run inside a [sandboxes.NAME] profile; see
                       "mx sandbox --help". "none" disables it for this worker.
  --mx-tools SPEC      which mx tools the worker may call: all, parent-only,
                       none, or a comma-separated list such as
                       message_parent,read_worker. `set_worker_status:self`
                       allows a worker to report only its own status, and
                       `navigate` allows `mx back` / `mx worker open`. A child
                       can only narrow its parent's policy, never widen it.
  --objective, -O NAME shared objective this worker belongs to. The slug goes
                       on the record and the text of
                       .multiplexeur/objectives/NAME.md is folded into the
                       brief, so a whole team starts from the same goal.
                       "mx objective --help" writes and lists them.
  --open               attach to the new session after starting it

Examples:
  mx worker spawn --name auth --harness claude --task "Audit the auth flow"
  mx worker spawn --name audit --sandbox strict --mx-tools parent-only --task "Read the config"
  mx worker spawn --name api --objective de-risk-mx --task "Harden the spawn path"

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
agent describes can be replayed by hand and a team written by hand can be
handed to an agent unchanged:

  {
    "objective": "de-risk-mx",
    "directory": "/path/to/tree",
    "sandbox": "strict",
    "mx_tools": "parent-only",
    "workers": [
      {"name": "spawn-audit", "task": "Audit the spawn path", "harness": "omp"},
      {"name": "protocol", "task": "Check the report channel", "mx_tools": "none"}
    ]
  }

Only "workers" is required; each member needs a "name" and a "task". A member
that names no harness gets general.default_harness. A member may set its own
"mx_tools", which must be narrower than the team's.

Every member is checked before the first tmux session starts, so a bad name, a
repeated name, two names that map to the same session, an unknown harness or a
Prime member fails the whole call and starts nothing. tmux sessions cannot be
rolled back, so a failure after that point leaves the earlier members running;
the report names exactly which ones.

The report is one JSON object on stdout:

  {"created":[{"name":…,"session":…,"harness":…}],
   "failed":[{"name":…,"error":…}],
   "warnings":[{"name":…,"warning":…}]}

Exit status is 0 when at least one member started, 1 when none did.

Options:
  --file, -f PATH      path to the JSON spec
  --open               attach to the first created session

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
prime_session_file, prime_session_id, sandbox, mx_tools, has_outbox and
objective. --objective keeps only the workers of that team.
"#;

const WORKER_CHILDREN_HELP: &str = r#"mx worker children — list the workers below this one

Usage:
  mx worker children [--json] [--depth N]

Prints the workers whose parent is this session (MX_AGENT, or MX_WORKER).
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
.multiplexeur/workers/<stem>.inbox.cursor, so nothing is returned twice.

  --all     every worker that has an outbox; --json returns a dict per worker
  --json    machine-readable output
  --since   replay from a cursor without moving the stored one
  --reset   start over from the beginning

A half-written line (no newline yet) waits. A malformed line comes back with
"json": null and raises "skipped". A missing file reads as empty, and a
truncated one resets the cursor with a warning.
"#;

const WORKER_MESSAGES_HELP: &str = r#"mx worker messages — read what callers messaged a worker

Usage:
  mx worker messages [NAME] [--all] [--json] [--since CURSOR] [--reset]

Every message `mx worker send` (and every mx messaging tool) delivers to a
worker is appended to .multiplexeur/workers/<stem>.messages.jsonl, one JSON
line per message: {"ts":..., "from":..., "to":..., "text":..., "kind":"message"}.
This reads that log back. The cursor discipline is the inbox's: a plain read
advances the stored position (.multiplexeur/workers/<stem>.messages.cursor),
--since replays from a cursor without consuming, --reset starts over.

  --all     every worker that has a message log; --json returns a dict per worker
  --json    machine-readable output
  --since   replay from a cursor without moving the stored one
  --reset   start over from the beginning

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

const WORKER_STATUS_HELP: &str = r#"mx worker status — update a worker's status

Usage:
  mx worker status NAME STATE      running|waiting|done|error|paused|killed
  mx worker status STATE           from inside a worker: uses MX_AGENT/MX_WORKER

A worker reports completion with: mx worker status done

This sets a status and nothing else. To report a result your parent can read
back, use `mx worker submit-result` instead: it records the status and appends
one structured line to your outbox.
"#;

const OBJECTIVE_HELP: &str = r#"mx objective — the shared goal a set of workers answers to

Usage:
  mx objective list [--json]         list objectives and how many workers share them
  mx objective show NAME             print one objective's document
  mx objective write NAME [TEXT...]  create or replace it (--stdin to pipe, --force)
  mx objective rm NAME               delete the document (workers keep the slug)

An objective is a slug plus one Markdown file:
  .multiplexeur/objectives/<slug>.md

`mx worker spawn --objective NAME` records the slug on the worker and folds the
document into its brief, so every worker of a team starts from the same text
instead of from a task string repeated by hand. The file is written by the
orchestrator and read at spawn time: rewriting it does not change a team that is
already running. The slug is lowercased, non-alphanumerics become dashes, and
`--objective` accepts any spelling of the same name.
"#;

const FEEDBACK_HELP: &str = r#"mx feedback — the machine-wide problem box

Usage:
  mx feedback report --feedback TEXT [--context TEXT] [--stdin]
  mx feedback list [--json] [--limit N]
  mx feedback path

`report_feedback` (MCP) and `mx feedback report` (CLI) are the same channel: one
JSON line appended to a single file on this machine. Reports from every project
land there, so they survive a worktree being removed. Each line carries what
went wrong, the context the agent supplied, and the worker, parent, project,
session and harness mx already knows.

Options for report:
  --feedback TEXT   what went wrong (required unless --stdin)
  --context TEXT    what the agent had at the time: task, files, error, attempt
  --stdin           read --feedback from standard input (multiline allowed)

Options for list:
  --json            print a JSON array instead of readable blocks
  --limit N         show only the last N reports

The file is $XDG_DATA_HOME/multiplexeur/feedback.jsonl, or
~/.local/share/multiplexeur/feedback.jsonl. `mx feedback path` prints the exact
path and MX_FEEDBACK_FILE overrides it. This channel is always available, even
to workers with `--mx-tools none`.
"#;

const WORKER_SUBMIT_HELP: &str = r#"mx worker submit-result — report a result to your parent

Usage:
  mx worker submit-result [--ok|--fail] [--summary TEXT] [--files A,B]
                          [--blocked TEXT] [--stdin]
  mx worker submit-result NAME ...        report about another worker

Appends one line to the worker's outbox
(<dir>/sandbox/<name>/OUTBOX.jsonl) and sets the status: `--ok` (the default)
sets `done`, `--fail` sets `error`. The parent reads it with
`mx worker inbox NAME` (or the `read_worker` tool with `inbox: true`), which
returns each line exactly once.

Options:
  --ok, --fail         whether the work succeeded (default: --ok)
  --summary TEXT       what you did, in one line
  --files A,B          files you changed, comma separated
  --blocked TEXT       what stopped you, if anything
  --stdin              read --summary from standard input (multiline allowed)

The line is JSON: {"kind":"result","ok":true,"status":"done","summary":...,
"files":[...],"blocked":"","at":<epoch>}. A newline inside it is rejected, so
--stdin collapses line breaks into spaces.

From inside a worker the name is optional: MX_AGENT (or MX_WORKER) is used.
"#;

const WORKER_WAIT_HELP: &str = r#"mx worker wait [NAME...] [--objective NAME] [--parent NAME]
                [--idle|--no-idle] [--timeout SEC] — wait until workers finish

Usage:
  mx worker wait [NAME...] [--objective NAME] [--parent NAME] [--timeout SEC]

Waits for the named workers (all workers when none are named) until they stop
changing: a worker counts as finished when its status is done/error/killed, or
when its terminal output has been idle for six seconds. SEC defaults to 45 and
is capped at 120.

  --objective, -O NAME   wait for every worker of that objective, resolved on
                         each check, so a member spawned while you wait joins
                         the watch
  --parent NAME          wait for the direct children of that worker; an empty
                         string waits for the root workers
  --idle / --no-idle     allow or forbid the six-second idle rule

A scoped wait (--objective or --parent) starts with --no-idle: an idle worker
of a wave is usually one that is thinking, and reporting a wave as done while
half of it is still working is the mistake the rule causes. Pass --idle to get
the old behaviour back. A scope that matches no worker at all is an error, not
a quiet success.
"#;

const WORKER_RESTART_HELP: &str = r#"mx worker restart NAME [--fresh] [--sandbox P|none] [--mx-tools SPEC]

Usage:
  mx worker restart NAME [--fresh] [--sandbox P|none] [--mx-tools SPEC]

Restarts the worker's harness in the same session. An OMP worker resumes its
last conversation and a Prime worker resumes its session file; --fresh starts
a new conversation instead. Omitted options keep the recorded sandbox and tool
policy; `--sandbox none` lifts the sandbox and `--mx-tools all` restores an
unrestricted policy where the parent allows it. A child can never widen its
parent's policy, so a request that would do so fails before the worker is
stopped. `--mx-tools none` gives the worker no mx tools at all.
"#;

const WORKER_KILL_HELP: &str = r#"mx worker kill NAME [--forget] — close a worker's session

Usage:
  mx worker kill NAME [--forget]

Closes the tmux session; the record stays listed until --forget removes it.
Children of the worker are closed with it. A Prime worker has its resident
session stopped first.
"#;

const SANDBOX_HELP: &str = r#"mx sandbox — bubblewrap isolation profiles for workers

A sandbox profile is a [sandboxes.NAME] table in .multiplexeur/config.toml.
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
  devices = true
  unshare_user = false
  unshare_cgroup = false
  mask_sockets = true
  protect_repo = true
  extra_args = []

mx always mounts the worker's directory and the tmux socket read-write, and
.multiplexeur read-only; list the harness state directories a worker needs in
writable. A worker's record (and its mx_tools policy) therefore cannot be
edited from inside the sandbox. The only writable exception is the caller's
own status channel, used by `mx worker status done`; the host merges it.
Placeholders: {dir}, {root}, {home}, {session}, {name}, {uid}, {runtime}.
A profile with network = false is checked before tmux starts, so a host that
forbids network namespaces fails the launch with an explicit message instead
of running unsandboxed. network = "filtered" gives the worker its own
namespace plus a veth pair and an nftables table that allow TCP:443 only to
the resolved addresses of allow_domains, plus DNS to the host resolver; a
connection to loopback, RFC1918 or link-local space is dropped. An empty
allow_domains behaves exactly like network = false. The filter needs `ip`,
`nft` and CAP_NET_ADMIN and is removed when the worker is killed.
mx doctor reports the wrapper binary and the network probe for every profile.

Two protections are on by default. mask_sockets mounts over the host sockets
that hand out privileges (the systemd/D-Bus user bus, docker, podman,
containerd, the system bus): "systemd-run --user" otherwise runs a command on
the host, outside the sandbox. protect_repo keeps .git/config, .git/hooks, a
worktree's .git file and .env files read-only inside every writable directory,
so a worker cannot leave a hook or a config for the next command the user runs
there. Masking only touches paths that exist: bubblewrap creates a missing
mount point and leaves it behind on the host.

devices mounts bubblewrap's private /dev and a private /proc after the
recursive read-only bind (mounts are applied in order; mounted earlier they
are replaced by the host's). unshare_user adds --unshare-user
--disable-userns so a worker cannot build a user namespace inside the
sandbox; it is off by default because it also stops bubblewrap itself from
running inside the sandbox, and some harnesses wrap their own commands.
unshare_cgroup adds --unshare-cgroup-try. --new-session stays off: it closes
TIOCSTI but also removes /dev/tty, which harnesses need.

Not implemented yet: --deadline/--warn-at, mx worker spawn --brief, and purging
a worker's files (mx worker rm --purge).
mx sandbox test and "mx doctor" are the checks that exist today.
"#;

const INIT_HELP: &str = r#"mx init — write .multiplexeur/config.toml and .multiplexeur/ORCHESTRATOR.md

An existing valid config is kept. If the file no longer parses, mx saves a
config.toml.invalid backup and writes a fresh one.
"#;

const INSTALL_HELP: &str = r#"mx install claude|codex|prime|pi|omp|freepi|freebuff

Writes mx's wiring into that harness's own configuration, so mx works outside
a worker launched by mx: a project .mcp.json for Claude, CODEX_HOME/config.toml
for Codex, the user-level settings.json for Prime, .pi/ for Pi, .pi/mcp.json
plus a free-pi trust entry for free-pi, .agents/mcp.json for Freebuff and
.omp/extensions/ for OMP.
"#;

const DOCTOR_HELP: &str = r#"mx doctor — check tmux, harness binaries, sandbox wrappers and worker state
"#;

const LOG_HELP: &str = r#"mx log — read the project diagnostics log

Usage:
  mx log [--lines N] [--json] [--path]

Every failure mx reports — a command that exits non-zero, a warning from a
spawn or an inbox read, a dashboard action that did not stick, an MCP tool
error — is appended to .multiplexeur/mx.log, one line per event:

  2026-11-15T14:57:06Z pid=4242 v=0.1.0 cmd=worker spawn error spawn tmux ...

The file rotates to mx.log.1 at 1 MiB, so the newest problems are always the
ones present. The log is written only when .multiplexeur already exists.

  --lines N (default 40)  how many trailing entries to print
  --json                  {"path": ..., "lines": [...]}
  --path                  print the log file path only
"#;

const CONFIG_HELP: &str = r#"mx config — show the project root, the config files and every harness

Prints the project root, the project and global config.toml paths, the default
harness and session prefix, then one row per configured harness with its
label, whether its command is installed and that command.
"#;

const RESTORE_HELP: &str = r#"mx restore — recreate workers whose tmux session vanished

Sessions that are still alive are left untouched, and done/killed records are
skipped. Parents are restored before their children, so the dashboard tree is
rebuilt in order. Set general.restore_on_start to run it with the dashboard.
"#;

const MCP_HELP: &str = r#"mx mcp — mx's MCP server and its wiring

Usage:
  mx mcp          run the MCP server on stdio (harnesses start this themselves)
  mx mcp install  prepare the MCP wiring for every configured harness

The tools are spawn_worker, spawn_team, wait_workers, list_workers,
read_worker, message_worker, message_parent, message_children and
set_worker_status.
spawn_worker accepts name, task, harness, directory, sandbox, mx_tools and
objective. spawn_team accepts the same spec-level arguments plus a workers array
and starts the whole team in one call. read_worker takes inbox: true to read a
worker's reports instead of its terminal, and wait_workers takes an objective or
a parent to join a whole group.
"#;

const DASHBOARD_HELP: &str = r#"mx — the worker dashboard

j/k move, enter attaches to a session, / filters the list by name, harness,
status or task, enter applies the filter and esc clears it, ? shows the keys,
n creates a worker, r restarts, d marks done, p pauses, x closes the session
(history stays listed), X deletes the record permanently, q quits. The preview
keeps the whole capture: pgup/pgdn scroll it a page and home/end jump to the
oldest line and back to the live tail. L opens .multiplexeur/mx.log, the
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
spawn workers, how to read them back, and what the dashboard shows. `mx init`
writes the same text to .multiplexeur/ORCHESTRATOR.md.
"#;

/// Map a command path to its help page. "None" means the path is not a
/// command mx knows, and the caller falls back to the generic overview.
fn command_help(path: &[&str]) -> Option<String> {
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
        ("worker" | "workers", _) => WORKER_HELP,
        ("sandbox", _) => SANDBOX_HELP,
        ("objective", _) => OBJECTIVE_HELP,
        ("feedback", _) => FEEDBACK_HELP,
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
        ("install", _) => INSTALL_HELP,
        ("doctor", _) => DOCTOR_HELP,
        ("config", _) => CONFIG_HELP,
        ("restore", _) => RESTORE_HELP,
        ("mcp", _) => MCP_HELP,
        ("tui" | "dashboard", _) => DASHBOARD_HELP,
        ("back" | "home", _) => BACK_HELP,
        ("orchestrator-prompt" | "prompt", _) => ORCHESTRATOR_PROMPT_HELP,
        _ => return None,
    };
    Some(page.to_string())
}

fn command_path(args: &[String]) -> Vec<&str> {
    args.iter().map(String::as_str).collect()
}

/// `mx mcp` consumes only `--self NAME` and `--parent NAME`; anything else is a
/// typo, and starting a stdio server for `mx mcp installl` would look like a
/// success while doing nothing.
fn unknown_mcp_arg(tail: &[String]) -> Option<String> {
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
fn unimplemented_worker_hint(sub: &str) -> &'static str {
    match sub {
        "purge" | "rm-files" => "\n\n  not implemented; mx worker kill only closes the session",
        "test" => "\n\n  not implemented; check a profile with mx sandbox test PROFILE",
        _ => "",
    }
}

/// "mx COMMAND --help" is how an agent learns the real option list. Answering
/// with the generic index instead is what sent agents into mx's source tree.
/// "mx help COMMAND" is handled separately, at the top of run().
fn help_request(args: &[String]) -> Option<String> {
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

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    match run(args) {
        Ok(code) => std::process::exit(code),
        Err(err) => {
            // The error can embed a worker name, a session, a socket or a file
            // path read from a record; keep the usage text's line breaks but
            // drop escapes so a poisoned record cannot type to the terminal.
            let text = util::display_safe(&err, true);
            log::error("cli", &text);
            eprintln!("mx: {}", text);
            std::process::exit(1);
        }
    }
}

fn run(args: Vec<String>) -> Result<i32, String> {
    if args.is_empty() {
        let root = resolve_root(None)?;
        log::init(&root);
        let cfg = Config::load(&root)?;
        let socket = socket_for(&cfg, &root, None);
        return run_tui(Some(root), Some(Tmux::new(&socket)));
    }
    if matches!(args[0].as_str(), "-h" | "--help") {
        println!("{}", HELP);
        return Ok(0);
    }
    // "mx help COMMAND" prints the same page a command prints for its own
    // --help; without a known command it falls back to the overview.
    if args[0] == "help" {
        let page = command_help(&command_path(&args[1..])).unwrap_or_else(|| HELP.to_string());
        print!("{}", page);
        return Ok(0);
    }
    if args[0] == "--version" || args[0] == "-V" {
        // Falls back to the Cargo version when the build had no git checkout.
        println!("mx {}", util::version());
        return Ok(0);
    }
    let (mut root_arg, mut socket_arg, mut rest) = extract_globals(&args)?;
    // Also answer after the global options, the way --help does: the help
    // page lists --version beside --root and --socket, and a user typing
    // `mx --root DIR --version` should not get "unknown command".
    if rest.first().is_some_and(|a| a == "--version" || a == "-V") {
        println!("mx {}", util::version());
        return Ok(0);
    }
    // After the command, still honour --root/--socket for subcommands that do
    // not take free text. For send/spawn, the tail may legitimately contain
    // these words, so it stays untouched.
    if let Some(command) = rest.first().cloned() {
        let safe = matches!(
            command.as_str(),
            "list"
                | "ls"
                | "open"
                | "attach"
                | "go"
                | "capture"
                | "tail"
                | "read"
                | "status"
                | "restart"
                | "kill"
                | "rm"
                | "delete"
                | "doctor"
                | "config"
                | "restore"
                | "init"
                | "install"
                | "sandbox"
                | "mcp"
                | "spawn"
                | "new"
                | "tui"
                | "dashboard"
        ) || command == "worker"
            && rest.get(1).is_some_and(|s| {
                matches!(
                    s.as_str(),
                    "list"
                        | "ls"
                        | "open"
                        | "capture"
                        | "read"
                        | "tail"
                        | "children"
                        | "inbox"
                        | "status"
                        | "wait"
                        | "restart"
                        | "kill"
                        | "rm"
                        | "delete"
                        | "spawn"
                        | "new"
                        | "start"
                )
            });
        if safe {
            let mut kept = Vec::new();
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--root" | "-C" if i + 1 < rest.len() => {
                        root_arg = Some(rest[i + 1].clone());
                        i += 2;
                    }
                    "--socket" if i + 1 < rest.len() => {
                        socket_arg = Some(rest[i + 1].clone());
                        i += 2;
                    }
                    _ => {
                        kept.push(rest[i].clone());
                        i += 1;
                    }
                }
            }
            rest = kept;
        }
    }
    // Help is static text, so answer it before anything touches the
    // filesystem: a broken config or a missing directory must not hide the
    // documentation an agent is asking for.
    if let Some(page) = help_request(&rest) {
        print!("{}", page);
        return Ok(0);
    }
    let root = resolve_root(root_arg.as_deref())?;
    // Every diagnostic below - a failed command, a warning, a dashboard
    // action that did not stick - lands in the project's log. Done here
    // because the path needs the resolved root, and after resolve_root so a
    // bad root is not logged into the wrong project.
    log::init(&root);
    if rest.first().is_some_and(|c| c == "doctor") {
        return cmd_doctor(&root, socket_arg);
    }
    // These commands must work even when the config is broken: they are how a
    // user repairs or installs the integration, and how they read about
    // isolation profiles while a profile is broken.
    if let Some(command) = rest.first() {
        match command.as_str() {
            "init" => return cmd_init(&root),
            // The log is what you read when the config is the broken thing,
            // so it must answer before Config::load can fail.
            "log" | "logs" => return cmd_log(&root, &rest[1..]),
            "install" => return cmd_install(&root, &rest[1..]),
            "sandbox" => {
                if rest.get(1).is_some_and(|c| c == "test") {
                    return cmd_sandbox_test(&root, socket_arg, &rest[2..]);
                }
                print!("{}", SANDBOX_HELP);
                return Ok(0);
            }
            _ => {}
        }
    }
    let cfg = Config::load(&root)?;
    let socket = socket_for(&cfg, &root, socket_arg);
    let tmux = Tmux::new(&socket);
    let Some(command) = rest.first() else {
        return run_tui(Some(root), Some(tmux));
    };
    let command = command.as_str();
    let tail = &rest[1..];
    match command {
        "tui" | "dashboard" => run_tui(Some(root), Some(tmux)),
        "restore" => cmd_restore(&root, &cfg, &tmux),
        "config" => cmd_config(&root, &cfg),
        // sandbox is dispatched before the config loads: its page must be
        // readable while a profile is the thing that is broken.
        "sandbox" => unreachable!("sandbox is handled before config loading"),
        // The objective document is shared state: rewriting it mid-flight
        // would move the goal under a team that already read it. It belongs
        // to the orchestrator, so a restricted worker is refused outright
        // instead of being mapped onto a tool it happens to hold.
        "objective" | "objectives" => {
            enforce_objective_policy(&root, tail)?;
            cmd_objective(&root, tail)
        }
        // The feedback box is a machine-wide safety valve, not a worker tool:
        // it is deliberately outside the mx-tools policy so even a restricted
        // worker can report a broken harness.
        "feedback" | "feedbacks" => cmd_feedback(&root, tail),
        "worker" | "workers" => {
            // Help was already answered above: mx worker --help prints the
            // worker overview and mx worker spawn --help prints that
            // command's own options.
            let Some(sub) = tail.first() else {
                enforce_worker_policy(&root, "list", &[])?;
                return cmd_list(&root, &tmux, &[]);
            };
            let sub_args = &tail[1..];
            enforce_worker_policy(&root, sub, sub_args)?;
            match sub.as_str() {
                "list" | "ls" => cmd_list(&root, &tmux, sub_args),
                "children" => cmd_children(&root, &tmux, sub_args),
                "spawn" | "new" | "start" => cmd_spawn(&root, &cfg, &tmux, sub_args),
                "spawn-team" | "spawn_team" | "team" => {
                    cmd_spawn_team(&root, &cfg, &tmux, sub_args)
                }
                "open" | "attach" | "go" => cmd_open(&root, &tmux, sub_args),
                "send" | "message" => cmd_send(&root, &tmux, sub_args),
                "capture" | "tail" | "read" => cmd_capture(&root, &tmux, sub_args),
                "inbox" => cmd_inbox(&root, sub_args),
                "messages" => cmd_messages(&root, sub_args),
                "broadcast" => cmd_broadcast(&root, &tmux, sub_args),
                "status" => cmd_status(&root, sub_args),
                "submit-result" | "submit_result" | "submit" => {
                    cmd_submit_result(&root, sub_args)
                }
                "restart" => cmd_restart(&root, &cfg, &tmux, sub_args),
                "wait" => cmd_wait(&root, &tmux, sub_args),
                "kill" | "rm" | "delete" => cmd_kill(&root, &tmux, sub_args),
                other => Err(format!(
                    "unknown worker subcommand `{}`{}\n\n  mx worker list|spawn|open|send|capture|inbox|messages|broadcast|status|wait|restart|kill\n  mx worker --help shows every subcommand\n",
                    util::display_safe(other, false),
                    unimplemented_worker_hint(other)
                )),
            }
        }
        // Legacy spellings kept so existing scripts keep working.
        // The policy gate applies here too: routing them straight to the
        // cmd_* functions let a restricted worker bypass `mx worker ...`
        // by writing `mx list`, `mx kill` and friends.
        "list" | "ls" => {
            enforce_worker_policy(&root, "list", tail)?;
            cmd_list(&root, &tmux, tail)
        }
        "spawn" | "new" => cmd_spawn(&root, &cfg, &tmux, tail),
        "open" | "attach" | "go" => {
            enforce_worker_policy(&root, "open", tail)?;
            cmd_open(&root, &tmux, tail)
        }
        "send" => {
            enforce_worker_policy(&root, "send", tail)?;
            cmd_send(&root, &tmux, tail)
        }
        "capture" | "tail" => {
            enforce_worker_policy(&root, "capture", tail)?;
            cmd_capture(&root, &tmux, tail)
        }
        // The remaining worker subcommands are aliased too, so scripts do
        // not have to discover that `mx wait` exists but `mx read` does not.
        "read" => {
            enforce_worker_policy(&root, "capture", tail)?;
            cmd_capture(&root, &tmux, tail)
        }
        "message" => {
            enforce_worker_policy(&root, "send", tail)?;
            cmd_send(&root, &tmux, tail)
        }
        "wait" => {
            enforce_worker_policy(&root, "wait", tail)?;
            cmd_wait(&root, &tmux, tail)
        }
        "status" => {
            enforce_worker_policy(&root, "status", tail)?;
            cmd_status(&root, tail)
        }
        "restart" => {
            enforce_worker_policy(&root, "restart", tail)?;
            cmd_restart(&root, &cfg, &tmux, tail)
        }
        "kill" | "rm" => {
            enforce_worker_policy(&root, "kill", tail)?;
            cmd_kill(&root, &tmux, tail)
        }
        "delete" => {
            enforce_worker_policy(&root, "kill", tail)?;
            cmd_kill(&root, &tmux, tail)
        }
        "back" | "home" => {
            // `mx back` attaches the caller to the orchestrator session. A
            // worker that can call it can take over the orchestrator's
            // terminal, so it is gated as the `navigate` capability.
            enforce_worker_policy(&root, "back", tail)?;
            cmd_back(&cfg, &tmux, tail)
        }
        // Handled before config loading so a broken config can be diagnosed.
        "doctor" => unreachable!("doctor is dispatched before config loading"),
        "mcp" => {
            if tail.first().is_some_and(|c| c == "install") {
                let mut failed = 0;
                for (name, result) in mcpconfig::install(&root, &cfg) {
                    match result {
                        Ok(setup) if setup.args.is_empty() && setup.files.is_empty() => {
                            println!(
                                "mcp         {:<8} not supported yet",
                                util::display_safe(&name, false)
                            );
                        }
                        Ok(setup) => println!(
                            "mcp         {:<8} ready{} ({} file(s))",
                            util::display_safe(&name, false),
                            if setup.args.is_empty() {
                                " via project config"
                            } else {
                                " via launch args"
                            },
                            setup.files.len()
                        ),
                        Err(e) => {
                            println!(
                                "mcp         {:<8} failed: {}",
                                util::display_safe(&name, false),
                                util::display_safe(&e, false)
                            );
                            failed += 1;
                        }
                    }
                }
                if failed > 0 {
                    return Err(format!("{} harness(es) could not be configured", failed));
                }
                Ok(0)
            } else if let Some(other) = unknown_mcp_arg(&tail) {
                // `mx mcp` with no argument is the stdio server, but a typo
                // like `mx mcp installl` must not look like a success.
                return Err(format!(
                    "unknown mcp subcommand `{}`\n\n{}",
                    util::display_safe(&other, false),
                    MCP_HELP
                ));
            } else {
                // Codex does not pass the worker environment to MCP children,
                // so the spawn site states the parent explicitly.
                let opt = |flag: &str| {
                    tail.iter()
                        .position(|a| a == flag)
                        .and_then(|i| tail.get(i + 1))
                        .cloned()
                };
                let mut server = match opt("--self") {
                    Some(self_name) => mcp::Server::with_identity(
                        root.clone(),
                        cfg,
                        tmux,
                        self_name,
                        opt("--parent").unwrap_or_default(),
                    ),
                    None => mcp::Server::new(root.clone(), cfg, tmux),
                };
                server.run()?;
                Ok(0)
            }
        }
        "orchestrator-prompt" | "prompt" => {
            print!("{}", config::orchestrator_instructions());
            Ok(0)
        }
        other => Err(format!(
            "unknown command `{}`\n\n{}",
            util::display_safe(other, false),
            HELP
        )),
    }
}

fn socket_for(cfg: &Config, root: &Path, explicit: Option<String>) -> String {
    if let Some(socket) = explicit {
        return socket;
    }
    if !cfg.general.socket.trim().is_empty() {
        return cfg.general.socket.clone();
    }
    if let Ok(socket) = std::env::var("MX_TMUX_SOCKET") {
        if !socket.trim().is_empty() {
            return socket;
        }
    }
    project_socket(root)
}

/// One tmux server per project. Two projects can then both have a `tests`
/// worker without their sessions colliding on `mx-tests`.
pub fn project_socket(root: &Path) -> String {
    let canonical = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let hash = crate::util::fnv1a(&canonical.display().to_string());
    let name = canonical
        .file_name()
        .map(|n| crate::util::truncate_slug(&n.to_string_lossy(), 20))
        .unwrap_or_else(|| "project".to_string());
    // The project folder may already be named mx-something; avoid mx-mx-.
    let name = name.trim_start_matches("mx-").to_string();
    format!("mx-{}-{:08x}", name, hash as u32)
}

fn extract_globals(
    args: &[String],
) -> Result<(Option<String>, Option<String>, Vec<String>), String> {
    let mut root = None;
    let mut socket = None;
    let mut rest = Vec::new();
    let mut i = 0;
    // Global options are only recognised before the command. Past it, `--root`
    // may legitimately be part of a task or a message.
    let mut before_command = true;
    while i < args.len() {
        if !before_command {
            rest.extend(args[i..].iter().cloned());
            break;
        }
        match args[i].as_str() {
            "--root" | "-C" => {
                let value = args
                    .get(i + 1)
                    .ok_or_else(|| format!("{} needs a directory", args[i]))?;
                root = Some(value.clone());
                i += 2;
            }
            "--socket" => {
                let value = args
                    .get(i + 1)
                    .ok_or_else(|| "--socket needs a name".to_string())?;
                socket = Some(value.clone());
                i += 2;
            }
            // `--root=/dir` is the form scripts reach for first; treating
            // it as an unknown command wasted the whole invocation.
            other if other.starts_with("--root=") => {
                let value = other.trim_start_matches("--root=").to_string();
                if value.is_empty() {
                    return Err("--root needs a directory".to_string());
                }
                root = Some(value);
                i += 1;
            }
            other if other.starts_with("--socket=") => {
                let value = other.trim_start_matches("--socket=").to_string();
                if value.is_empty() {
                    return Err("--socket needs a name".to_string());
                }
                socket = Some(value);
                i += 1;
            }
            "--" => {
                before_command = false;
                i += 1;
            }
            _ => {
                before_command = false;
                rest.push(args[i].clone());
                i += 1;
            }
        }
    }
    Ok((root, socket, rest))
}

fn resolve_root(explicit: Option<&str>) -> Result<PathBuf, String> {
    let start = match explicit {
        Some(p) => PathBuf::from(p),
        None => env::current_dir().map_err(|e| format!("cannot read current directory: {}", e))?,
    };
    let start = start
        .canonicalize()
        .map_err(|e| {
            format!(
                "cannot access {}: {}",
                util::display_safe(&start.display().to_string(), false),
                util::display_safe(&e.to_string(), false)
            )
        })?;
    if explicit.is_none() {
        // MX_PROJECT is the project that owns this agent session. It must win
        // over cwd: a harness may run a command from a subdirectory or from
        // outside the tree, and children must stay in the same orchestration.
        if let Ok(project) = env::var("MX_PROJECT") {
            if !project.trim().is_empty() {
                let path = PathBuf::from(project.trim());
                return path
                    .canonicalize()
                    .map_err(|e| {
            format!(
                "invalid MX_PROJECT `{}`: {}",
                util::display_safe(&path.display().to_string(), false),
                util::display_safe(&e.to_string(), false)
            )
        });
            }
        }
    }
    // Walk up to the nearest project marker when no explicit root is given.
    if explicit.is_none() {
        let mut cur = Some(start.as_path());
        while let Some(dir) = cur {
            if dir.join(".multiplexeur/config.toml").exists()
                || dir.join(".git").exists()
                || dir.join(".multiplexeur").exists()
            {
                return Ok(dir.to_path_buf());
            }
            cur = dir.parent();
        }
    }
    Ok(start)
}

fn cmd_restore(root: &Path, cfg: &Config, tmux: &Tmux) -> Result<i32, String> {
    let restored = worker::restore(root, cfg, tmux)?;
    if restored.is_empty() {
        println!("No worker to restore; every live session is still running.");
        return Ok(0);
    }
    let mut failed = 0;
    for item in restored {
        match item.result {
            Ok(desc) => println!("restored  {}", util::display_safe(&desc, false)),
            Err(e) => {
                println!(
                    "failed    {}: {}",
                    util::display_safe(&item.name, false),
                    util::display_safe(&e, false)
                );
                failed += 1;
            }
        }
    }
    if failed > 0 {
        return Err(format!("{} worker(s) could not be restored", failed));
    }
    Ok(0)
}

fn cmd_install(root: &Path, args: &[String]) -> Result<i32, String> {
    let Some(harness) = args.first() else {
        return Err("usage: mx install claude|codex|prime|pi|omp|freepi|freebuff".to_string());
    };
    if let Some(option) = args.iter().find(|arg| arg.starts_with('-')) {
        return Err(format!(
            "unknown option '{}' for mx install\n\nusage: mx install claude|codex|prime|pi|omp|freepi|freebuff",
            util::display_safe(option, false)
        ));
    }
    if let Some(extra) = args.get(1) {
        return Err(format!(
            "unexpected argument '{}' for mx install\n\nusage: mx install claude|codex|prime|pi|omp|freepi|freebuff",
            util::display_safe(extra, false)
        ));
    }
    match mcpconfig::install_into_harness(root, harness) {
        Ok(files) => {
            println!(
                "{} integration installed for {}",
                util::display_safe(harness, false),
                util::display_safe(&root.display().to_string(), false)
            );
            for file in files {
                println!("  {}", util::display_safe(&file.display().to_string(), false));
            }
            match crate::harness::HarnessKind::from_name(harness).as_str() {
                "codex" => println!("  restart codex, then check with `codex mcp list`"),
                "claude" => println!("  restart claude in this project, then check with `/mcp`"),
                "prime" => {
                    println!(
                        "  restart prime-agent, then run `await mcp.list_tools(\"mx\")` (user-level settings)"
                    )
                }
                "pi" => println!("  restart pi in this project, then check with `pi mcp list`"),
                "freepi" => println!(
                    "  restart free-pi in this project, then check with `/mcp` (the project is trusted)"
                ),
                "freebuff" => println!(
                    "  restart freebuff in this project, then check its server list (`.agents/mcp.json`)"
                ),
                _ => println!("  restart omp in this project, then check with `/tools`"),
            }
            Ok(0)
        }
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod install_tests {
    use super::*;

    #[test]
    fn install_rejects_unknown_options() {
        let root = Path::new("/tmp");
        for args in [
            vec!["--dry-run".to_string()],
            vec!["codex".to_string(), "--dry-run".to_string()],
            vec!["codex".to_string(), "extra".to_string()],
        ] {
            let err = cmd_install(root, &args).unwrap_err();
            assert!(
                err.contains("usage: mx install claude|codex|prime|pi|omp"),
                "{}",
                err
            );
        }
        assert!(cmd_install(root, &["--dry-run".to_string()])
            .unwrap_err()
            .contains("unknown option '--dry-run'"));
    }

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|a| a.to_string()).collect()
    }

    #[test]
    fn every_help_flag_answers_without_the_generic_index() {
        // Each pair must reach the command's own page: a generic index here
        // is what made agents read mx's source to find out which flags exist.
        let cases: &[(&[&str], &str)] = &[
            (&["worker", "spawn", "--help"], "--mx-tools SPEC"),
            (&["worker", "list", "--help"], "prime_session_file"),
            (&["worker", "inbox", "--help"], "--since CURSOR"),
            (&["worker", "--help"], "mx worker capture NAME"),
            (&["sandbox", "--help"], "[sandboxes.NAME]"),
            (&["spawn", "--help"], "--sandbox"),
            (&["help", "worker", "spawn"], "--harness, -H NAME"),
            (&["help", "sandbox"], "network = false"),
            (&["init", "--help"], "config.toml.invalid"),
            (&["restore", "--help"], "restore_on_start"),
            (&["mcp", "--help"], "spawn_worker"),
        ];
        for (args, needle) in cases {
            let args = strings(args);
            let page = if args.first().map(String::as_str) == Some("help") {
                command_help(&command_path(&args[1..])).unwrap_or_else(|| HELP.to_string())
            } else {
                help_request(&args).unwrap_or_else(|| panic!("{args:?} was not answered"))
            };
            assert!(page.contains(needle), "{args:?} lacks {needle}:\n{page}");
        }
    }

    #[test]
    fn help_flags_in_payload_positions_are_left_alone() {
        // A worker name or a message is not a command path: treating these as
        // queries would swallow the user's text instead of sending it.
        for args in [
            strings(&["worker", "send", "reviewer", "--help"]),
            strings(&["worker", "capture", "reviewer", "-h"]),
            strings(&["worker", "spawn", "--name", "x", "--task", "fix --help"]),
        ] {
            assert!(help_request(&args).is_none(), "{args:?} was hijacked");
        }
    }

    #[test]
    fn undocumented_capabilities_name_themselves_as_missing() {
        // inbox and log graduated from gap notes to real subcommands; the
        // remaining gaps still name themselves.
        assert!(unimplemented_worker_hint("purge").contains("not implemented"));
        assert!(unimplemented_worker_hint("log").is_empty());
        assert!(unimplemented_worker_hint("inbox").is_empty());
        // The generic path stays empty: an unknown word should read like a
        // typo, not like a feature promise.
        assert!(unimplemented_worker_hint("bogus").is_empty());
    }
}

fn cmd_init(root: &Path) -> Result<i32, String> {
    ensure_dir(&project_state_dir(root))
        .map_err(|e| format!("cannot create .multiplexeur: {}", e))?;
    let path = project_config_path(root);
    if path.exists() {
        // If the file does not parse, `init` is the repair command: keep the
        // broken file as a backup and write a fresh one.
        let valid = Config::load(root).is_ok();
        if valid {
            println!(
                "config already exists: {}",
                util::display_safe(&path.display().to_string(), false)
            );
        } else {
            let backup = path.with_extension("toml.invalid");
            let _ = fs::copy(&path, &backup);
            fs::write(&path, config::default_config_text())
                .map_err(|e| {
            format!(
                "cannot write {}: {}",
                util::display_safe(&path.display().to_string(), false),
                util::display_safe(&e.to_string(), false)
            )
        })?;
            println!(
                "config was invalid; wrote a fresh one (backup: {})",
                util::display_safe(&backup.display().to_string(), false)
            );
        }
    } else {
        fs::write(&path, config::default_config_text())
            .map_err(|e| {
            format!(
                "cannot write {}: {}",
                util::display_safe(&path.display().to_string(), false),
                util::display_safe(&e.to_string(), false)
            )
        })?;
        println!(
            "created {}",
            util::display_safe(&path.display().to_string(), false)
        );
    }
    let notes = project_state_dir(root).join("ORCHESTRATOR.md");
    if !notes.exists() {
        fs::write(&notes, config::orchestrator_instructions())
            .map_err(|e| {
            format!(
                "cannot write {}: {}",
                util::display_safe(&notes.display().to_string(), false),
                util::display_safe(&e.to_string(), false)
            )
        })?;
    }
    println!(
        "Add this to your orchestrator instructions if useful:\n  See {}",
        util::display_safe(&notes.display().to_string(), false)
    );
    Ok(0)
}

fn cmd_config(root: &Path, cfg: &Config) -> Result<i32, String> {
    println!(
        "project root  {}",
        util::display_safe(&root.display().to_string(), false)
    );
    println!(
        "project file  {}",
        util::display_safe(&project_config_path(root).display().to_string(), false)
    );
    println!(
        "global file   {}",
        util::display_safe(&util::global_config_path().display().to_string(), false)
    );
    // Harness names, labels and commands come from config, so a file with
    // escapes must not reach the terminal verbatim.
    println!(
        "default       {}",
        util::display_safe(&cfg.general.default_harness, false)
    );
    println!(
        "session prefix {}",
        util::display_safe(&cfg.general.session_prefix, false)
    );
    println!();
    for h in &cfg.harnesses {
        let found = which(&first_token(&h.command));
        let mark = if found.is_some() { "ok" } else { "missing" };
        println!(
            "{:<10} {:<14} {:<8} {}",
            util::display_safe(&h.name, false),
            util::display_safe(&h.label, false),
            mark,
            util::display_safe(&h.command, false)
        );
    }
    Ok(0)
}

fn cmd_list(root: &Path, tmux: &Tmux, args: &[String]) -> Result<i32, String> {
    let json = args.iter().any(|a| a == "--json");
    let mut objective = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => i += 1,
            "--objective" | "-O" => {
                objective = Some(args.get(i + 1).ok_or("--objective needs a name")?.clone());
                i += 2;
            }
            other => {
                return Err(format!(
                "unknown list option `{}`\n\n  usage: mx worker list [--json] [--objective NAME]",
                util::display_safe(other, false)
            ))
            }
        }
    }
    let mut workers = registry::list(root)?;
    if let Some(name) = objective.as_deref() {
        let slug = crate::objective::slug(name);
        workers.retain(|w| &*w.objective == slug);
    }
    // Only Prime consumers need the config at this point; a project without
    // Prime workers must keep listing even if the file has become invalid.
    let cfg = if workers.iter().any(|w| {
        crate::harness::HarnessKind::from_name(&w.harness).status_source()
            == crate::harness::StatusSource::PrimeRoster
    }) {
        Some(Config::load(root)?)
    } else {
        None
    };
    if let Some(cfg) = cfg.as_ref() {
        if let Some(warning) = refresh_statuses(root, cfg, tmux, &mut workers) {
            log::warning("status", &warning);
        }
    } else {
        refresh_tmux_statuses(root, tmux, &mut workers);
    }
    if json {
        // Reuse the registry serializer: a hand-written subset silently lost
        // parent/depth/socket and broke worker-to-children messaging.
        let items: Vec<String> = workers.iter().map(registry::to_json_line).collect();
        println!("[{}]", items.join(","));
        return Ok(0);
    }
    if workers.is_empty() {
        println!("No workers yet. Start one with `mx spawn --name auth --task \"...\"`.");
        return Ok(0);
    }
    println!(
        "{:<22} {:<9} {:<9} {:<7} {}",
        "NAME", "HARNESS", "STATUS", "AGE", "TASK"
    );
    for a in &workers {
        let task = a.task.lines().next().unwrap_or("");
        println!(
            "{:<22} {:<9} {:<9} {:<7} {}",
            util::display_safe(&a.name, false),
            util::display_safe(&a.harness, false),
            util::display_safe(a.status_label(), false),
            human_age(a.updated),
            shorten_path(&util::display_safe(task, false), 70)
        );
    }
    Ok(0)
}

/// List the direct children of the calling worker. The native extensions use
/// this instead of `mx worker list`, so a `message_children`-only policy does
/// not need the broader `list_workers` capability.
fn cmd_children(root: &Path, tmux: &Tmux, args: &[String]) -> Result<i32, String> {
    let mut json = false;
    let mut depth: u64 = 1;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => {
                json = true;
                i += 1;
            }
            "--depth" | "-D" => {
                let raw = args.get(i + 1).ok_or("--depth needs a number")?;
                depth = raw.parse().map_err(|_| {
                    format!(
                        "invalid depth `{}`\n\n  usage: mx worker children [--json] [--depth N]",
                        util::display_safe(raw, false)
                    )
                })?;
                if depth == 0 {
                    return Err("--depth must be at least 1".to_string());
                }
                i += 2;
            }
            other => {
                return Err(format!(
                "unknown children option `{}`\n\n  usage: mx worker children [--json] [--depth N]",
                util::display_safe(other, false)
            ))
            }
        }
    }
    let me = worker::infer_parent(None);
    if me.trim().is_empty() {
        return Err(
            "mx worker children needs MX_AGENT or MX_WORKER; run it from inside a worker"
                .to_string(),
        );
    }
    let all = registry::list(root)?;
    let mut children: Vec<Worker> = all
        .iter()
        .filter(|w| {
            // depth 1 means the direct children, which is what this command
            // reported before it had a knob. Distinguishing that case keeps
            // the old answer exact even if the parent links contain a loop.
            if depth == 1 {
                return &*w.parent == me;
            }
            let mut current = w.name.clone();
            for _ in 0..depth {
                let Some(worker) = all.iter().find(|a| a.name == current) else {
                    return false;
                };
                if &*worker.parent == me {
                    return true;
                }
                if worker.parent.is_empty() {
                    return false;
                }
                current = worker.parent.clone();
            }
            false
        })
        .cloned()
        .collect();
    refresh_tmux_statuses(root, tmux, &mut children);
    if json {
        let items: Vec<String> = children.iter().map(registry::to_json_line).collect();
        println!("[{}]", items.join(","));
        return Ok(0);
    }
    if children.is_empty() {
        println!("No children.");
        return Ok(0);
    }
    for a in &children {
        println!(
            "{:<22} {:<9} {}",
            util::display_safe(&a.name, false),
            util::display_safe(a.status_label(), false),
            util::display_safe(&a.session, false)
        );
    }
    Ok(0)
}

fn cmd_spawn(root: &Path, cfg: &Config, tmux: &Tmux, args: &[String]) -> Result<i32, String> {
    // A restricted worker drives mx through the CLI as well as through MCP.
    // Refuse the command here so the policy is not just a prompt hint.
    enforce_worker_policy_for(
        root,
        "spawn",
        args,
        std::env::var("MX_PARENT").ok().as_deref(),
    )?;
    let mut name = None;
    let mut harness = None;
    let mut task = None;
    let mut dir = None;
    let mut sandbox = None;
    let mut mx_tools = None;
    let mut objective = String::new();
    let mut open = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--name" | "-n" => {
                name = Some(args.get(i + 1).ok_or("--name needs a value")?.clone());
                i += 2;
            }
            "--harness" | "-H" => {
                harness = Some(args.get(i + 1).ok_or("--harness needs a value")?.clone());
                i += 2;
            }
            "--task" | "-t" => {
                task = Some(args.get(i + 1).ok_or("--task needs a value")?.clone());
                i += 2;
            }
            "--dir" | "-d" => {
                dir = Some(args.get(i + 1).ok_or("--dir needs a value")?.clone());
                i += 2;
            }
            "--sandbox" | "-S" => {
                sandbox = Some(
                    args.get(i + 1)
                        .ok_or("--sandbox needs a profile name")?
                        .clone(),
                );
                i += 2;
            }
            "--mx-tools" => {
                mx_tools = Some(
                    args.get(i + 1)
                        .ok_or("--mx-tools needs `all`, `parent-only`, `none` or a list")?
                        .clone(),
                );
                i += 2;
            }
            "--objective" | "-O" => {
                objective = args
                    .get(i + 1)
                    .ok_or("--objective needs a name; see `mx objective list`")?
                    .clone();
                i += 2;
            }
            "--open" => {
                open = true;
                i += 1;
            }
            other if other.starts_with('-') => {
                // Name the flags agents ask about by name: half of the
                // preflight in the wild is checking whether they exist.
                if other == "--brief" {
                    return Err(
                        "unknown spawn option `--brief`: not implemented yet; pass the text\n  through --task, or write a file and reference it from the task".to_string(),
                    );
                }
                if other == "--deadline" || other == "--warn-at" || other == "--on-deadline" {
                    return Err(format!(
                        "unknown spawn option `{}`: deadlines are not implemented yet; a\n  worker runs until it finishes or is killed",
                        util::display_safe(other, false)
                    ));
                }
                if other == "--label" {
                    return Err(
                        "unknown spawn option `--label`: not implemented yet; --name is the only\n  identifier, and it is shown verbatim in the dashboard".to_string(),
                    );
                }
                return Err(format!(
                    "unknown spawn option `{}`\n\n  run `mx worker spawn --help` for the options mx accepts",
                    util::display_safe(other, false)
                ));
            }
            other => {
                if task.is_none() {
                    task = Some(other.to_string());
                } else {
                    return Err(format!(
                        "unexpected argument `{}`",
                        util::display_safe(other, false)
                    ));
                }
                i += 1;
            }
        }
    }
    let task = task.unwrap_or_default();
    let name = name.unwrap_or_else(worker::generate_name);
    let harness = harness.unwrap_or_else(|| cfg.general.default_harness.clone());
    let dir = dir.map(PathBuf::from);
    let spawned = worker::spawn(
        root,
        cfg,
        tmux,
        SpawnRequest {
            name,
            harness,
            task,
            dir,
            resume: false,
            fresh: false,
            created: None,
            orchestrator: None,
            parent: None,
            prime_session_file: None,
            prime_session_id: None,
            sandbox,
            mx_tools,
            objective,
        },
    )?;
    for warning in &spawned.warnings {
        log::warning("spawn", warning);
    }
    println!(
        "{}  {}  {}",
        util::display_safe(&spawned.agent.session, false),
        util::display_safe(&spawned.agent.name, false),
        util::display_safe(&spawned.agent.harness, false)
    );
    if open {
        enter_agent(&spawned.agent, cfg, tmux)?;
    }
    Ok(0)
}

/// Start several workers from one JSON specification.
///
/// The file is the same shape the MCP `spawn_team` tool takes, so a spec a
/// harness writes can be replayed by hand, and a spec debugged by hand can be
/// handed to a harness unchanged.
fn cmd_spawn_team(root: &Path, cfg: &Config, tmux: &Tmux, args: &[String]) -> Result<i32, String> {
    enforce_worker_policy_for(
        root,
        "spawn-team",
        args,
        std::env::var("MX_PARENT").ok().as_deref(),
    )?;
    let mut file = None;
    let mut open = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--open" => {
                open = true;
                i += 1;
            }
            "--file" | "-f" => {
                file = Some(
                    args.get(i + 1)
                        .ok_or("--file needs a path to a JSON team spec")?
                        .clone(),
                );
                i += 2;
            }
            other if other.starts_with('-') => {
                return Err(format!(
                    "unknown spawn-team option `{}`\n\n  usage: mx worker spawn-team --file SPEC.json [--open]\n  run `mx worker spawn-team --help` for the spec shape",
                    util::display_safe(other, false)
                ))
            }
            other => {
                if file.is_some() {
                    return Err("mx worker spawn-team takes one spec file".to_string());
                }
                file = Some(other.to_string());
                i += 1;
            }
        }
    }
    let path = file.ok_or(
        "mx worker spawn-team needs a spec file: mx worker spawn-team --file team.json\n\n  run `mx worker spawn-team --help` for the spec shape",
    )?;
    // The path is read raw, but every message that carries it is display text.
    let text = std::fs::read_to_string(&path).map_err(|e| {
        format!(
            "cannot read {}: {}",
            util::display_safe(&path, false),
            util::display_safe(&e.to_string(), false)
        )
    })?;
    let spec = registry::Json::parse(&text).map_err(|e| {
        format!(
            "{}: {}",
            util::display_safe(&path, false),
            util::display_safe(&e, false)
        )
    })?;
    let spec = worker::team_spec_from_json(&spec, &cfg.general.default_harness).map_err(|e| {
        format!(
            "{}: {}",
            util::display_safe(&path, false),
            util::display_safe(&e, false)
        )
    })?;
    let parent = std::env::var("MX_PARENT")
        .ok()
        .filter(|p| !p.trim().is_empty());
    // An absent parent means "infer it from the environment", which is what
    // `worker::infer_parent` does for a single spawn. A team must behave the
    // same way, or a harness-driven team would be rooted while its
    // individually spawned workers are not.
    let parent = match parent {
        Some(name) => Some(name),
        None => {
            let inferred = worker::infer_parent(None);
            if inferred.is_empty() {
                None
            } else {
                Some(inferred)
            }
        }
    };
    let requests = spec.requests(parent, &cfg.general.default_harness);
    let team = worker::spawn_team(root, cfg, tmux, requests)?;
    println!("{}", team.to_json());
    for spawned in &team.created {
        for warning in &spawned.warnings {
            log::warning(
                &format!("spawn-team {}", util::display_safe(&spawned.agent.name, false)),
                warning,
            );
        }
    }
    if open {
        if let Some(first) = team.created.first() {
            enter_agent(&first.agent, cfg, tmux)?;
        }
    }
    // A batch where nothing started is a failure even though the report was
    // produced: an orchestrator parsing the exit code must not read a
    // team of zero as success.
    if team.created.is_empty() {
        return Ok(1);
    }
    Ok(0)
}

/// Apply this worker's mx tool policy to a `mx worker` subcommand.
fn enforce_worker_policy(root: &Path, sub: &str, args: &[String]) -> Result<(), String> {
    let parent = std::env::var("MX_PARENT").ok();
    enforce_worker_policy_for(root, sub, args, parent.as_deref())
}

/// The worker driving this CLI process.
///
/// The tmux pane wins over the environment: a sandboxed worker that unsets
/// MX_AGENT/MX_WORKER is still the session its pane belongs to, and the tmux
/// server answers that lookup. A pane that does not belong to a recorded
/// worker (the orchestrator's own shell, a plain terminal) is not a worker
/// identity, so the environment remains the fallback for harnesses that run
/// mx without a pane.
fn caller_name(root: &Path) -> Option<String> {
    if let Some(name) = caller_from_pane(root) {
        return Some(name);
    }
    // MX_AGENT can disappear inside a harness subagent; MX_WORKER is the
    // stable fallback mx sets for exactly that case.
    env::var("MX_AGENT")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| env::var("MX_WORKER").ok().filter(|v| !v.trim().is_empty()))
}

fn caller_from_pane(root: &Path) -> Option<String> {
    let socket = env::var("MX_TMUX_SOCKET")
        .ok()
        .filter(|v| !v.trim().is_empty())?;
    let pane = env::var("TMUX_PANE")
        .ok()
        .filter(|v| !v.trim().is_empty())?;
    let tmux = Tmux::new(socket.trim());
    let session = tmux.display_message(pane.trim(), "#{session_name}")?;
    registry::list(root)
        .ok()?
        .into_iter()
        .find(|w| &*w.session == session)
        .map(|w| w.name.to_string())
}

/// The orchestrator (no identity) is never restricted, and records without a
/// policy keep the historical unrestricted behaviour. A restricted worker is
/// checked against its record, never its `MX_TOOLS`, and a pane whose record
/// was deleted is restricted to nothing.
/// Gate `mx objective`. Reading the shared goal is always allowed: the
/// document is world-readable inside `.multiplexeur` and the brief already
/// carries its text, so `list` and `show` hand a worker nothing it cannot
/// already see. Writing is the orchestrator's alone - rewriting the document
/// mid-flight would move the goal under a team that already read it - so a
/// restricted worker is refused outright instead of being mapped onto a tool
/// it happens to hold.
fn enforce_objective_policy(root: &Path, args: &[String]) -> Result<(), String> {
    let read_only = matches!(
        args.first().map(String::as_str),
        None | Some("list" | "ls" | "show" | "cat")
    );
    if read_only {
        return Ok(());
    }
    let Some(agent) = caller_name(root) else {
        return Ok(());
    };
    let Some(record) = registry::find(root, &agent)? else {
        return Ok(());
    };
    let Some(names) = record.mx_tools else {
        return Ok(());
    };
    let policy = crate::policy::ToolPolicy::from_names(names);
    if policy.is_unrestricted() {
        return Ok(());
    }
    Err(format!(
        "worker is restricted to: {} (not allowed: mx objective write; ask your parent to write it)",
        util::display_safe(&policy.describe(), false)
    ))
}

fn enforce_worker_policy_for(
    root: &Path,
    sub: &str,
    args: &[String],
    parent: Option<&str>,
) -> Result<(), String> {
    let Some(agent) = caller_name(root) else {
        return Ok(());
    };
    let policy = match registry::find(root, &agent)? {
        Some(record) => record
            .mx_tools
            .map(crate::policy::ToolPolicy::from_names)
            .unwrap_or_else(crate::policy::ToolPolicy::all),
        None => crate::policy::ToolPolicy::from_names(Vec::<String>::new()),
    };
    if policy.is_unrestricted() {
        return Ok(());
    }
    let tool = crate::policy::tool_for_command(sub, args.first().map(String::as_str), parent);
    let Some(tool) = tool else {
        return Err(format!(
            "worker is restricted to: {} (not allowed: mx worker {})",
            util::display_safe(&policy.describe(), false),
            util::display_safe(sub, false)
        ));
    };
    if !policy.allows(tool) {
        return Err(format!(
            "worker is restricted to: {} (not allowed: {})",
            util::display_safe(&policy.describe(), false),
            util::display_safe(tool, false)
        ));
    }
    if tool == "set_worker_status" && policy.status_self_only() {
        // `mx worker status NAME STATE` targets NAME; a one-word form is a
        // state for the caller. Under the socket identity, unsetting the
        // environment does not change who the caller is.
        let target = status_target(args).unwrap_or(agent.as_str());
        if target != agent {
            return Err(
                "tool set_worker_status:self does not allow setting another worker's status"
                    .to_string(),
            );
        }
    }
    Ok(())
}

fn status_target<'a>(args: &'a [String]) -> Option<&'a str> {
    const STATES: &[&str] = &["running", "waiting", "done", "error", "paused", "killed"];
    match (args.first(), args.get(1)) {
        (Some(name), Some(_)) => Some(name.as_str()),
        (Some(single), None) if STATES.contains(&single.as_str()) => None,
        (Some(name), None) => Some(name.as_str()),
        _ => None,
    }
}

fn cmd_open(root: &Path, tmux: &Tmux, args: &[String]) -> Result<i32, String> {
    let name = args.first().ok_or("mx open needs an agent name")?;
    let agent = find_agent(root, name)?;
    let cfg = Config::load(root)?;
    enter_agent(&agent, &cfg, tmux)
}

fn cmd_send(root: &Path, tmux: &Tmux, args: &[String]) -> Result<i32, String> {
    let name = args.first().ok_or("mx send needs an agent name")?;
    let text = args[1..].join(" ");
    if text.trim().is_empty() {
        return Err("mx send needs a message".to_string());
    }
    // Accept a session name too, then send through the locked helper so a
    // concurrent kill cannot be resurrected by the status write.
    let agent = find_agent(root, name)?;
    worker::send(root, tmux, &agent.name, &text)?;
    Ok(0)
}

fn cmd_capture(root: &Path, _tmux: &Tmux, args: &[String]) -> Result<i32, String> {
    let name = args.first().ok_or("mx capture needs an agent name")?;
    let mut lines = 80usize;
    let json = args.iter().any(|a| a == "--json");
    if let Some(pos) = args.iter().position(|a| a == "--lines" || a == "-n") {
        lines = args
            .get(pos + 1)
            .and_then(|v| v.parse().ok())
            .ok_or("--lines needs a number")?;
    }
    let agent = find_agent(root, name)?;
    let target = worker::tmux_for(&agent);
    // remain-on-exit keeps the pane after the harness exits, and that final
    // output is exactly what an orchestrator wants to read. Refusing here
    // made the CLI disagree with the MCP `read_worker` tool.
    if !target.has_session(&agent.session) {
        return Err(format!(
            "worker `{}` has no session",
            util::display_safe(&agent.name, false)
        ));
    }
    let raw = target.capture(&agent.session, lines)?;
    let mut clean = sanitize_terminal_text(&raw);
    if !json {
        clean = trim_blank_edges(&clean);
    }
    let clean = clean.trim_end();
    if json {
        println!(
            "{{\"name\":{},\"session\":{},\"status\":{},\"output\":{}}}",
            registry::json_string(&agent.name),
            registry::json_string(&agent.session),
            registry::json_string(&agent.status),
            registry::json_string(clean)
        );
    } else {
        println!("{}", clean);
    }
    Ok(0)
}

fn trim_blank_edges(text: &str) -> String {
    let mut lines: Vec<&str> = text.lines().collect();
    while lines.first().is_some_and(|l| l.trim().is_empty()) {
        lines.remove(0);
    }
    while lines.last().is_some_and(|l| l.trim().is_empty()) {
        lines.pop();
    }
    lines.join("\n")
}

/// `mx worker inbox`: read the JSONL outbox a worker writes from inside its
/// sandbox, advancing a persisted cursor so messages are read exactly once.
/// Pull-only and read-only: the outbox itself is never modified.
fn cmd_inbox(root: &Path, args: &[String]) -> Result<i32, String> {
    let mut name: Option<String> = None;
    let mut all = false;
    let mut json = false;
    let mut since: Option<inbox::Cursor> = None;
    let mut reset = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--all" => {
                all = true;
                i += 1;
            }
            "--json" => {
                json = true;
                i += 1;
            }
            "--reset" => {
                reset = true;
                i += 1;
            }
            "--since" => {
                let value = args.get(i + 1).ok_or("--since needs a cursor")?;
                since = Some(inbox::Cursor::decode(value)?);
                i += 2;
            }
            other if other.starts_with('-') => {
                return Err(format!(
                    "unknown inbox option `{}`\n\nusage: mx worker inbox [NAME] [--all] [--json] [--since CURSOR] [--reset]",
                    util::display_safe(other, false)
                ))
            }
            other => {
                if name.is_some() {
                    return Err("mx worker inbox takes one worker name".to_string());
                }
                name = Some(other.to_string());
                i += 1;
            }
        }
    }
    let options = inbox::Options {
        since,
        reset,
        // A replay from an explicit cursor must not move the stored position;
        // a plain read and --reset both persist where they stopped.
        persist: since.is_none(),
    };
    if since.is_some() && all {
        return Err("--since takes one worker; it cannot be combined with --all".to_string());
    }
    if name.is_some() && all {
        // Silently ignoring the name would read every worker while the caller
        // believes it asked for one.
        return Err("mx worker inbox takes a name or --all, not both".to_string());
    }
    if since.is_some() && reset {
        return Err("--since and --reset both choose a starting point; use one".to_string());
    }
    if all {
        let mut results = Vec::new();
        for worker in registry::list(root)? {
            // Only workers that actually have an outbox appear in the dict.
            if !inbox::has_outbox(&worker) {
                continue;
            }
            let outcome = inbox::read(root, &worker, &options)?;
            for warning in &outcome.warnings {
                log::warning("inbox", warning);
            }
            results.push((worker.name.clone(), outcome));
        }
        if json {
            let items: Vec<String> = results
                .iter()
                .map(|(name, outcome)| {
                    format!(
                        "{}:{{\"cursor\":{},\"lines\":{},\"skipped\":{}}}",
                        registry::json_string(name),
                        outcome
                            .cursor
                            .as_ref()
                            .map(|c| registry::json_string(c))
                            .unwrap_or_else(|| "null".to_string()),
                        outcome.lines_json(),
                        outcome.skipped
                    )
                })
                .collect();
            println!("{{\"workers\":{{{}}}}}", items.join(","));
        } else {
            for (name, outcome) in &results {
                print_inbox_lines(name, outcome, &mut std::io::stdout());
            }
        }
        return Ok(0);
    }
    let name = name.ok_or("mx worker inbox needs a worker name or --all")?;
    let worker = registry::find(root, &name)?.ok_or_else(|| {
        format!(
            "unknown worker '{}'",
            util::display_safe(&name, false)
        )
    })?;
    let outcome = inbox::read(root, &worker, &options)?;
    for warning in &outcome.warnings {
        log::warning("inbox", warning);
    }
    if json {
        println!(
            "{{\"name\":{},\"cursor\":{},\"lines\":{},\"skipped\":{}}}",
            registry::json_string(&worker.name),
            outcome
                .cursor
                .as_ref()
                .map(|c| registry::json_string(c))
                .unwrap_or_else(|| "null".to_string()),
            outcome.lines_json(),
            outcome.skipped
        );
    } else {
        // Human output distinguishes "nothing new" (silence) from "this
        // worker never wrote anything", which JSON consumers read from the
        // null cursor instead.
        if outcome.present {
            print_inbox_lines(&worker.name, &outcome, &mut std::io::stdout());
        } else {
            println!(
                "{}: no OUTBOX.jsonl yet ({})",
                util::display_safe(&worker.name, false),
                util::display_safe(&outcome.path.display().to_string(), false)
            );
        }
    }
    Ok(0)
}

/// Human output: one prefixed line per message. A malformed line still
/// prints, marked as such, so nothing is swallowed silently.
fn print_inbox_lines(name: &str, outcome: &inbox::Outcome, out: &mut impl std::io::Write) {
    // `name` is a worker record name and `text` a line of its outbox: both are
    // untrusted display data on a human path.
    let name = crate::util::display_safe(name, false);
    for line in &outcome.lines {
        let text = crate::util::display_safe(&line.text, false);
        match line.json_text() {
            Some(json) => {
                let _ = writeln!(out, "{}:{}  {}", name, line.number, json);
            }
            None => {
                let _ = writeln!(out, "{}:{}  invalid JSON: {}", name, line.number, text);
            }
        }
    }
    let _ = out.flush();
}

/// `mx worker messages NAME`: read what callers messaged this worker, as
/// `worker::send` appended it to the message log. The same surface as
/// `read_worker` with `messages: true`: a stored cursor advances on a plain
/// read, `--since` replays without consuming, `--reset` starts over.
fn cmd_messages(root: &Path, args: &[String]) -> Result<i32, String> {
    let mut name: Option<String> = None;
    let mut all = false;
    let mut json = false;
    let mut since: Option<inbox::Cursor> = None;
    let mut reset = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--all" => {
                all = true;
                i += 1;
            }
            "--json" => {
                json = true;
                i += 1;
            }
            "--reset" => {
                reset = true;
                i += 1;
            }
            "--since" => {
                let value = args.get(i + 1).ok_or("--since needs a cursor")?;
                since = Some(inbox::Cursor::decode(value)?);
                i += 2;
            }
            other if other.starts_with('-') => {
                return Err(format!(
                    "unknown messages option `{}`\n\nusage: mx worker messages [NAME] [--all] [--json] [--since CURSOR] [--reset]",
                    util::display_safe(other, false)
                ))
            }
            other => {
                if name.is_some() {
                    return Err("mx worker messages takes one worker name".to_string());
                }
                name = Some(other.to_string());
                i += 1;
            }
        }
    }
    let options = inbox::Options {
        since,
        reset,
        persist: since.is_none(),
    };
    if since.is_some() && all {
        return Err("--since takes one worker; it cannot be combined with --all".to_string());
    }
    if name.is_some() && all {
        return Err("mx worker messages takes a name or --all, not both".to_string());
    }
    if since.is_some() && reset {
        return Err("--since and --reset both choose a starting point; use one".to_string());
    }
    if all {
        let mut results = Vec::new();
        for worker in registry::list(root)? {
            if !messages::has_log(root, &worker.name) {
                continue;
            }
            let outcome = messages::read(root, &worker, &options)?;
            for warning in &outcome.warnings {
                log::warning("messages", warning);
            }
            results.push((worker.name.clone(), outcome));
        }
        if json {
            let items: Vec<String> = results
                .iter()
                .map(|(name, outcome)| {
                    format!(
                        "{}:{{\"cursor\":{},\"lines\":{},\"skipped\":{}}}",
                        registry::json_string(name),
                        outcome
                            .cursor
                            .as_ref()
                            .map(|c| registry::json_string(c))
                            .unwrap_or_else(|| "null".to_string()),
                        outcome.lines_json(),
                        outcome.skipped
                    )
                })
                .collect();
            println!("{{\"workers\":{{{}}}}}", items.join(","));
        } else {
            for (name, outcome) in &results {
                print_inbox_lines(name, outcome, &mut std::io::stdout());
            }
        }
        return Ok(0);
    }
    let name = name.ok_or("mx worker messages needs a worker name or --all")?;
    let worker = registry::find(root, &name)?.ok_or_else(|| {
        format!(
            "unknown worker '{}'",
            util::display_safe(&name, false)
        )
    })?;
    let outcome = messages::read(root, &worker, &options)?;
    for warning in &outcome.warnings {
        log::warning("messages", warning);
    }
    if json {
        println!(
            "{{\"name\":{},\"cursor\":{},\"lines\":{},\"skipped\":{}}}",
            registry::json_string(&worker.name),
            outcome
                .cursor
                .as_ref()
                .map(|c| registry::json_string(c))
                .unwrap_or_else(|| "null".to_string()),
            outcome.lines_json(),
            outcome.skipped
        );
    } else {
        // Human output distinguishes "nothing new" (silence) from "this
        // worker was never messaged", which JSON consumers read from the
        // null cursor instead.
        if outcome.present {
            print_inbox_lines(&worker.name, &outcome, &mut std::io::stdout());
        } else {
            println!(
                "{}: no messages yet ({})",
                util::display_safe(&worker.name, false),
                util::display_safe(&outcome.path.display().to_string(), false)
            );
        }
    }
    Ok(0)
}

/// `mx worker broadcast`: one message to every live worker of a scope, with
/// the same exclusion rule as the MCP tool (the caller and its ancestors are
/// never targets) and the same report.
fn cmd_broadcast(root: &Path, tmux: &Tmux, args: &[String]) -> Result<i32, String> {
    let mut objective: Option<String> = None;
    let mut parent: Option<String> = None;
    let mut message: Vec<String> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--objective" => {
                let value = args.get(i + 1).ok_or("--objective needs a name")?;
                if objective.is_some() {
                    return Err("--objective takes one objective".to_string());
                }
                objective = Some(value.clone());
                i += 2;
            }
            "--parent" => {
                let value = args.get(i + 1).ok_or("--parent needs a name")?;
                if parent.is_some() {
                    return Err("--parent takes one name".to_string());
                }
                parent = Some(value.clone());
                i += 2;
            }
            other if other.starts_with('-') && message.is_empty() => {
                return Err(format!(
                    "unknown broadcast option `{}`\n\nusage: mx worker broadcast --objective NAME|--parent NAME MESSAGE",
                    util::display_safe(other, false)
                ))
            }
            other => {
                message.push(other.to_string());
                i += 1;
            }
        }
    }
    let text = message.join(" ");
    if text.trim().is_empty() {
        return Err("mx worker broadcast needs a message".to_string());
    }
    let scope = match (objective, parent) {
        (Some(objective), _) => worker::BroadcastScope::Objective(objective),
        (None, Some(parent)) => worker::BroadcastScope::Parent(parent),
        (None, None) => {
            return Err(
                "mx worker broadcast needs --objective NAME or --parent NAME".to_string(),
            );
        }
    };
    // The plain CLI knows no caller identity outside a worker; the same
    // broadcast from inside a worker excludes the caller chain.
    let caller = caller_name(root).unwrap_or_default();
    let result = worker::broadcast(root, tmux, &caller, &scope, &text)?;
    println!(
        "Delivered to: {}. Failed: {}.",
        if result.delivered.is_empty() {
            "none".to_string()
        } else {
            result.delivered.join(", ")
        },
        if result.failed.is_empty() {
            "none".to_string()
        } else {
            result.failed.join("; ")
        }
    );
    if result.delivered.is_empty() {
        return Ok(1);
    }
    Ok(0)
}

fn cmd_status(root: &Path, args: &[String]) -> Result<i32, String> {
    const STATES: &[&str] = &["running", "waiting", "done", "error", "paused", "killed"];
    // MX_AGENT is lost in some harness subagent environments; MX_WORKER is
    // the stable fallback mx sets for exactly that case.
    let env_agent = env::var("MX_AGENT")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| env::var("MX_WORKER").ok().filter(|v| !v.trim().is_empty()));
    let (name, status) =
        match (args.first(), args.get(1), env_agent.as_deref()) {
            (Some(a), Some(s), _) => (a.clone(), s.clone()),
            (Some(s), None, Some(a)) if STATES.contains(&s.as_str()) => (a.to_string(), s.clone()),
            _ => return Err(
                "usage: mx worker status NAME STATE (or, inside an agent: mx worker status done)"
                    .to_string(),
            ),
        };
    let agent = worker::set_status(root, &name, &status)?;
    println!(
        "{} {}",
        util::display_safe(&agent.name, false),
        util::display_safe(&agent.status, false)
    );
    Ok(0)
}

/// `mx worker submit-result`: record a structured result and set the status.
///
/// Two writes, in this order: the outbox line first, then the status. A
/// status without a line would make `wait_workers` return a worker whose
/// result a parent can never read.
fn cmd_submit_result(root: &Path, args: &[String]) -> Result<i32, String> {
    let mut name: Option<String> = None;
    let mut ok = true;
    let mut summary: Option<String> = None;
    let mut files: Vec<String> = Vec::new();
    let mut blocked: Option<String> = None;
    let mut from_stdin = false;
    let env_agent = env::var("MX_AGENT")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| env::var("MX_WORKER").ok().filter(|v| !v.trim().is_empty()));
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--ok" => {
                ok = true;
                i += 1;
            }
            "--fail" | "--error" => {
                ok = false;
                i += 1;
            }
            "--stdin" => {
                from_stdin = true;
                i += 1;
            }
            "--summary" => {
                summary = Some(
                    args.get(i + 1)
                        .ok_or("--summary needs text")?
                        .to_string(),
                );
                i += 2;
            }
            "--files" => {
                let value = args.get(i + 1).ok_or("--files needs a list")?;
                files = value
                    .split(',')
                    .map(|f| f.trim())
                    .filter(|f| !f.is_empty())
                    .map(|f| f.to_string())
                    .collect();
                i += 2;
            }
            "--blocked" => {
                blocked = Some(args.get(i + 1).ok_or("--blocked needs text")?.to_string());
                i += 2;
            }
            other if other.starts_with('-') => {
                return Err(format!(
                    "unknown submit-result option `{}`\n\nusage: mx worker submit-result [--ok|--fail] [--summary TEXT] [--files A,B] [--blocked TEXT] [--stdin] [NAME]",
                    util::display_safe(other, false)
                ))
            }
            other => {
                if name.is_some() {
                    return Err("mx worker submit-result takes one worker name".to_string());
                }
                name = Some(other.to_string());
                i += 1;
            }
        }
    }
    if from_stdin && summary.is_some() {
        return Err("--stdin and --summary both give the summary; use one".to_string());
    }
    if from_stdin {
        let mut text = String::new();
        std::io::Read::read_to_string(&mut std::io::stdin(), &mut text)
            .map_err(|e| format!("cannot read stdin: {}", e))?;
        summary = Some(text.trim().to_string());
    }
    let name = match (name, env_agent) {
        (Some(name), _) => name,
        (None, Some(agent)) => agent,
        (None, None) => {
            return Err(
                "mx worker submit-result needs a worker name, or MX_AGENT/MX_WORKER when called from inside a worker"
                    .to_string(),
            )
        }
    };
    let worker = registry::find(root, &name)?
        .ok_or_else(|| format!("unknown worker `{}`", util::display_safe(&name, false)))?;
    let summary = summary.unwrap_or_default();
    let blocked = blocked.unwrap_or_default();
    // The line format has no room for a newline: a second line would be read
    // as a second report. Multi-line summaries (--stdin) are folded to spaces.
    let line = inbox::result_line(&inbox::ResultLine {
        ok,
        status: if ok { "done" } else { "error" },
        summary: &fold_lines(&summary),
        files: &files,
        blocked: &fold_lines(&blocked),
    });
    let path = inbox::append_line(&worker, &line)?;
    let agent = worker::set_status(root, &name, if ok { "done" } else { "error" })?;
    println!(
        "{} {} {}",
        util::display_safe(&agent.name, false),
        util::display_safe(&agent.status, false),
        util::display_safe(&path.display().to_string(), false)
    );
    Ok(0)
}

/// The machine-wide feedback box. `report` is what agents and the OMP native
/// tool call; `list` and `path` are for the human collecting the reports.
fn cmd_feedback(root: &Path, args: &[String]) -> Result<i32, String> {
    let Some(sub) = args.first().map(String::as_str) else {
        print!("{}", FEEDBACK_HELP);
        return Ok(0);
    };
    let tail = &args[1..];
    match sub {
        "report" | "submit" => {
            let mut feedback: Option<String> = None;
            let mut context = String::new();
            let mut from_stdin = false;
            let mut i = 0;
            while i < tail.len() {
                match tail[i].as_str() {
                    "--feedback" | "--message" => {
                        feedback = Some(
                            tail.get(i + 1)
                                .ok_or("mx feedback report --feedback needs text")?
                                .clone(),
                        );
                        i += 2;
                    }
                    "--context" => {
                        context = tail
                            .get(i + 1)
                            .ok_or("mx feedback report --context needs text")?
                            .clone();
                        i += 2;
                    }
                    "--stdin" => {
                        from_stdin = true;
                        i += 1;
                    }
                    other => {
                        return Err(format!(
                            "unknown feedback report option `{other}`\n\n  mx feedback report --feedback TEXT [--context TEXT] [--stdin]"
                        ));
                    }
                }
            }
            if from_stdin {
                let mut text = String::new();
                std::io::Read::read_to_string(&mut std::io::stdin(), &mut text)
                    .map_err(|e| format!("cannot read feedback from stdin: {e}"))?;
                feedback = Some(text);
            }
            let feedback = feedback.ok_or(
                "mx feedback report needs --feedback TEXT (or --stdin); see `mx feedback --help`",
            )?;
            if feedback.trim().is_empty() {
                return Err("feedback must not be empty".to_string());
            }
            let file = crate::feedback::path();
            let entry = crate::feedback::new(root, feedback, context);
            crate::feedback::append(&file, &entry)?;
            println!(
                "Feedback saved to {}. Thanks — it is kept on this machine, not in the project.",
                file.display()
            );
            Ok(0)
        }
        "list" | "ls" => {
            let mut json = false;
            let mut limit: Option<usize> = None;
            let mut i = 0;
            while i < tail.len() {
                match tail[i].as_str() {
                    "--json" => {
                        json = true;
                        i += 1;
                    }
                    "--limit" => {
                        let value = tail
                            .get(i + 1)
                            .ok_or("mx feedback list --limit needs a number")?;
                        limit = Some(value.parse().map_err(|_| {
                            format!("invalid --limit `{value}`; expected a positive integer")
                        })?);
                        i += 2;
                    }
                    other => {
                        return Err(format!(
                            "unknown feedback list option `{other}`\n\n  mx feedback list [--json] [--limit N]"
                        ));
                    }
                }
            }
            let mut entries = crate::feedback::read(&crate::feedback::path());
            if let Some(limit) = limit {
                if entries.len() > limit {
                    let from = entries.len() - limit;
                    entries.drain(..from);
                }
            }
            if json {
                let lines: Vec<String> = entries
                    .iter()
                    .map(|entry| entry.to_json_line())
                    .collect();
                println!("[{}]", lines.join(","));
            } else if entries.is_empty() {
                println!(
                    "No feedback yet. Agents can report with the `report_feedback` tool or\n`mx feedback report --feedback TEXT --context TEXT`."
                );
            } else {
                for entry in &entries {
                    print!("{}", entry.display());
                    println!();
                }
            }
            Ok(0)
        }
        "path" => {
            println!("{}", crate::feedback::path().display());
            Ok(0)
        }
        other => Err(format!(
            "unknown feedback subcommand `{other}`\n\n  mx feedback report|list|path"
        )),
    }
}

/// The shared objective document a team of workers answers to. Written by the
/// orchestrator, read at spawn time: `mx worker spawn --objective NAME` records
/// the slug and folds the text into the brief of every worker that carries it.
fn cmd_objective(root: &Path, args: &[String]) -> Result<i32, String> {
    let Some(sub) = args.first().map(String::as_str) else {
        print!("{}", OBJECTIVE_HELP);
        return Ok(0);
    };
    let rest = &args[1..];
    match sub {
        "list" | "ls" => {
            let json = rest.iter().any(|a| a == "--json");
            let workers = registry::list(root)?;
            let entries = crate::objective::list(root);
            if json {
                let items: Vec<String> = entries
                    .iter()
                    .map(|(slug, path)| {
                        let count = workers.iter().filter(|w| &*w.objective == slug.as_str()).count();
                        format!(
                            "{{\"objective\":{},\"workers\":{},\"path\":{}}}",
                            registry::json_string(slug),
                            count,
                            registry::json_string(&path.display().to_string())
                        )
                    })
                    .collect();
                println!("[{}]", items.join(","));
                return Ok(0);
            }
            // A worker may carry an objective whose document was never
            // written, or was removed later. Naming them keeps the count from
            // silently disagreeing with `mx worker list`.
            let mut orphans: Vec<&str> = workers
                .iter()
                .filter(|w| !w.objective.is_empty() && !entries.iter().any(|(s, _)| s == &*w.objective))
                .map(|w| &*w.objective)
                .collect();
            orphans.sort();
            orphans.dedup();
            if entries.is_empty() && orphans.is_empty() {
                println!(
                    "No objectives yet. Create one with `mx objective write NAME \"goal\"`, then\nspawn a team with `mx worker spawn --objective NAME ...`."
                );
                return Ok(0);
            }
            if !entries.is_empty() {
                println!("{:<28} {:<8} {}", "OBJECTIVE", "WORKERS", "FILE");
                for (slug, path) in &entries {
                    let count = workers.iter().filter(|w| &*w.objective == slug.as_str()).count();
                    println!(
                        "{:<28} {:<8} {}",
                        util::display_safe(slug, false),
                        count,
                        shorten_path(&util::display_safe(&path.display().to_string(), false), 60)
                    );
                }
            }
            if !orphans.is_empty() {
                println!();
                let named: Vec<String> = orphans
                    .iter()
                    .map(|slug| util::display_safe(slug, false))
                    .collect();
                println!("workers with no document: {}", named.join(", "));
            }
            Ok(0)
        }
        "show" | "cat" => {
            let name = rest
                .first()
                .ok_or("mx objective show needs a name; see `mx objective list`")?;
            let slug = crate::objective::slug(name);
            match crate::objective::read(root, &slug) {
                Some(text) if !text.is_empty() => {
                    // The document is written by the orchestrator but lives in
                    // a file mx does not control: keep its line breaks, drop
                    // any escape or control character.
                    println!("{}", util::display_safe(&text, true));
                    Ok(0)
                }
                Some(_) => {
                    println!("{}: the document is empty", util::display_safe(&slug, false));
                    Ok(0)
                }
                None => Err(format!(
                    "no objective named `{}` ({}); see `mx objective list`",
                    util::display_safe(&slug, false),
                    util::display_safe(&crate::objective::path(root, &slug).display().to_string(), false)
                )),
            }
        }
        "write" | "new" | "set" => {
            let mut stdin = false;
            let mut force = false;
            let mut name = None;
            let mut words = Vec::new();
            for arg in rest {
                match arg.as_str() {
                    "--stdin" => stdin = true,
                    "--force" | "-f" => force = true,
                    other if other.starts_with('-') => {
                        return Err(format!(
                            "unknown objective option `{}`\n\n  usage: mx objective write NAME [TEXT...] [--stdin] [--force]",
                            util::display_safe(other, false)
                        ))
                    }
                    other => {
                        if name.is_none() {
                            name = Some(other.to_string());
                        } else {
                            words.push(other.to_string());
                        }
                    }
                }
            }
            let name = name.ok_or("mx objective write needs a name")?;
            let slug = crate::objective::slug(&name);
            let mut text = if stdin {
                let mut buffer = String::new();
                std::io::Read::read_to_string(&mut std::io::stdin(), &mut buffer)
                    .map_err(|e| format!("cannot read stdin: {}", e))?;
                buffer
            } else {
                words.join(" ")
            };
            if text.trim().is_empty() {
                return Err(
                    "the objective text is empty; pass it as an argument or with --stdin".to_string(),
                );
            }
            if !text.ends_with('\n') {
                text.push('\n');
            }
            let existing = crate::objective::path(root, &slug);
            if existing.is_file() && !force {
                return Err(format!(
                    "objective `{}` already exists ({}); pass --force to replace it",
                    util::display_safe(&slug, false),
                    util::display_safe(&existing.display().to_string(), false)
                ));
            }
            let path = crate::objective::write(root, &slug, &text)?;
            println!(
                "{} {}",
                util::display_safe(&slug, false),
                util::display_safe(&path.display().to_string(), false)
            );
            Ok(0)
        }
        "rm" | "remove" | "delete" => {
            let name = rest
                .first()
                .ok_or("mx objective rm needs a name; see `mx objective list`")?;
            let slug = crate::objective::slug(name);
            crate::objective::remove(root, &slug)?;
            println!("removed {}", util::display_safe(&slug, false));
            Ok(0)
        }
        other => Err(format!(
            "unknown objective subcommand `{}`\n\n  mx objective list|show|write|rm\n  mx objective --help explains the file",
            util::display_safe(other, false)
        )),
    }
}

/// Anything that has to fit on one JSONL line cannot carry a line break.
fn fold_lines(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn cmd_back(cfg: &Config, tmux: &Tmux, args: &[String]) -> Result<i32, String> {
    let target = args.first().cloned().unwrap_or_else(|| {
        if !cfg.general.orchestrator_session.trim().is_empty() {
            cfg.general.orchestrator_session.trim().to_string()
        } else if let Ok(v) = env::var("MX_ORCHESTRATOR") {
            v
        } else {
            String::new()
        }
    });
    if target.trim().is_empty() {
        return Err(
            "no orchestrator session known; pass one explicitly: mx back SESSION".to_string(),
        );
    }
    if !tmux.has_session(&target) {
        return Err(format!(
            "orchestrator session `{}` is not running",
            util::display_safe(&target, false)
        ));
    }
    enter_session(&target, tmux)?;
    Ok(0)
}

fn cmd_wait(root: &Path, tmux: &Tmux, args: &[String]) -> Result<i32, String> {
    let mut timeout = 45u64;
    let mut names = Vec::new();
    let mut objective = String::new();
    let mut parent = None;
    let mut idle_settle = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--timeout" | "-t" => {
                timeout = args
                    .get(i + 1)
                    .and_then(|v| v.parse().ok())
                    .ok_or("--timeout needs seconds")?;
                i += 2;
            }
            "--objective" | "-O" => {
                objective = args
                    .get(i + 1)
                    .ok_or("--objective needs a name; see `mx objective list`")?
                    .clone();
                i += 2;
            }
            "--parent" => {
                let value = args
                    .get(i + 1)
                    .ok_or("--parent needs a worker name, or an empty string for the roots")?
                    .clone();
                parent = Some(value);
                i += 2;
            }
            "--idle" => {
                idle_settle = Some(true);
                i += 1;
            }
            "--no-idle" => {
                idle_settle = Some(false);
                i += 1;
            }
            other if other.starts_with('-') => {
                return Err(format!(
                    "unknown wait option `{}`\n\n  usage: mx worker wait [NAME...] [--objective NAME] [--parent NAME]\n     [--idle|--no-idle] [--timeout SEC]",
                    util::display_safe(other, false)
                ));
            }
            other => {
                names.push(other.to_string());
                i += 1;
            }
        }
    }
    // A scoped wait defaults to the strict rule: only a reported status ends
    // it. A false idle join would report a whole wave as done.
    let scoped = !objective.trim().is_empty() || parent.is_some();
    let idle_settle = idle_settle.unwrap_or(!scoped);
    let names = if names.is_empty() { None } else { Some(names) };
    let report = worker::wait(
        root,
        tmux,
        &worker::WaitRequest {
            names,
            objective,
            parent,
            idle_settle,
            timeout_secs: timeout,
        },
    )?;
    // The report names workers and their statuses, both read from records.
    println!("{}", util::display_safe(&report, false));
    Ok(0)
}

fn cmd_restart(root: &Path, cfg: &Config, tmux: &Tmux, args: &[String]) -> Result<i32, String> {
    let mut name = None;
    let mut fresh = false;
    let mut sandbox = None;
    let mut mx_tools = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--fresh" => {
                fresh = true;
                i += 1;
            }
            "--sandbox" | "-S" => {
                sandbox = Some(
                    args.get(i + 1)
                        .ok_or("--sandbox needs a profile name")?
                        .clone(),
                );
                i += 2;
            }
            "--mx-tools" => {
                mx_tools = Some(
                    args.get(i + 1)
                        .ok_or("--mx-tools needs `all`, `parent-only`, `none` or a list")?
                        .clone(),
                );
                i += 2;
            }
            other if other.starts_with('-') => {
                return Err(format!(
                    "unknown restart option `{}`\n\nusage: mx worker restart NAME [--fresh] [--sandbox NAME|none] [--mx-tools all|parent-only|none|LIST]",
                    util::display_safe(other, false)
                ))
            }
            other => {
                if name.is_some() {
                    return Err("mx worker restart takes one worker name".to_string());
                }
                name = Some(other.to_string());
                i += 1;
            }
        }
    }
    let name = name.ok_or("mx worker restart needs an agent name")?;
    let agent = worker::restart_with(root, cfg, tmux, &name, fresh, sandbox, mx_tools)?;
    println!(
        "{} restarted in {}",
        util::display_safe(&agent.name, false),
        util::display_safe(&agent.session, false)
    );
    Ok(0)
}

fn cmd_kill(root: &Path, tmux: &Tmux, args: &[String]) -> Result<i32, String> {
    // "mx worker rm --purge NAME" and "mx worker kill NAME --purge" both put
    // the flag where the other expects the payload, so scan every position.
    // A worker name may itself start with dashes - the spawn path accepts
    // them - so an option-looking argument is only rejected when no record
    // carries that exact name. Without this, `kill --weird` could never
    // close the worker `spawn --name --weird` had just created.
    let named = |a: &String| registry::find(root, a).ok().flatten().is_some();
    if let Some(other) = args
        .iter()
        .find(|a| a.starts_with("--") && *a != "--forget" && !named(a))
    {
        if other == "--purge" {
            return Err(
                "unknown kill option `--purge`: not implemented yet; kill closes the tmux\n  session and keeps the record (--forget removes the record)".to_string(),
            );
        }
        return Err(format!(
            "unknown kill option `{}`\n\n  usage: mx worker kill NAME [--forget]",
            util::display_safe(other, false)
        ));
    }
    // The flag may precede the name ("kill --forget NAME"); taking the
    // first argument blindly made `--forget` the worker name, so the command
    // printed success while removing nothing.
    let forget = args.iter().any(|a| a == "--forget");
    let name = args
        .iter()
        // Skip only the flag itself: a worker name may legally start with a
        // single dash, and rejecting it was a regression.
        .find(|a| a.as_str() != "--forget")
        .ok_or("mx kill needs an agent name")?;
    worker::kill(root, tmux, name, forget)?;
    if forget {
        println!("{} removed", util::display_safe(name, false));
    } else {
        println!("{} closed", util::display_safe(name, false));
    }
    Ok(0)
}

/// Harness name a sandbox probe uses: a fresh /bin/sh, never a configured one.
const PROBE_HARNESS: &str = "mx-sandbox-probe";

/// One named check a probe performed.
struct SandboxCheck {
    label: String,
    ok: bool,
    detail: String,
}

/// What a probe observed for a single profile.
struct SandboxReport {
    profile: String,
    launched: bool,
    detail: String,
    output: String,
    checks: Vec<SandboxCheck>,
}

impl SandboxReport {
    fn ok(&self) -> bool {
        self.launched && self.checks.iter().all(|check| check.ok)
    }

    fn human(&self) -> String {
        use std::fmt::Write as _;
        let mut out = String::new();
        // Profile names, probe details and check labels come from config and
        // from a launched process, so they are untrusted display data.
        let profile = crate::util::display_safe(&self.profile, false);
        if self.launched && self.ok() {
            let _ = writeln!(out, "sandbox {}   ok", profile);
        } else if self.launched {
            let _ = writeln!(out, "sandbox {}   FAILED", profile);
        } else {
            let _ = writeln!(
                out,
                "sandbox {}   did not launch: {}",
                profile,
                crate::util::display_safe(&self.detail, false)
            );
        }
        for check in &self.checks {
            let mark = if check.ok { "ok" } else { "failed" };
            let _ = writeln!(
                out,
                "    {:<28} {} {}",
                crate::util::display_safe(&check.label, false),
                mark,
                crate::util::display_safe(&check.detail, false)
            );
        }
        out
    }

    fn to_json_line(&self) -> String {
        let checks: Vec<String> = self
            .checks
            .iter()
            .map(|check| {
                format!(
                    r#"{{"name":{},"ok":{},"detail":{}}}"#,
                    registry::json_string(&check.label),
                    check.ok,
                    registry::json_string(&check.detail)
                )
            })
            .collect();
        format!(
            r#"{{"profile":{},"launched":{},"ok":{},"detail":{},"checks":[{}],"output":{}}}"#,
            registry::json_string(&self.profile),
            self.launched,
            self.ok(),
            registry::json_string(&self.detail),
            checks.join(","),
            registry::json_string(&self.output)
        )
    }
}

/// Worker name for a profile probe: Latin, short, and safe to clean up.
fn probe_worker_name(profile: &str) -> String {
    let mut name = String::from("mx-sbprobe-");
    for c in profile.chars() {
        if name.chars().count() >= 44 {
            break;
        }
        if c.is_ascii_alphanumeric() || "-_.".contains(c) {
            name.push(c);
        } else {
            name.push('.');
        }
    }
    name
}

/// Launch a throwaway worker inside one profile and report what it isolates.
/// mx doctor checks the wrapper binary and the network probe; only a real
/// spawn proves the profile starts and that the mounts hold.
fn probe_sandbox(root: &Path, cfg: &Config, tmux: &Tmux, profile: &str) -> SandboxReport {
    let unlaunched = |detail: String| SandboxReport {
        profile: profile.to_string(),
        launched: false,
        detail,
        output: String::new(),
        checks: Vec::new(),
    };
    let name = probe_worker_name(profile);
    // A previous run may have died between spawn and cleanup.
    let _ = worker::kill(root, tmux, &name, true);
    let dir = std::env::temp_dir().join(format!("mx-sandbox-test-{}-{}", name, std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    if let Err(e) = ensure_dir(&dir) {
        return unlaunched(e.to_string());
    }
    let channel = registry::status_channel(root, &name);
    let state = project_state_dir(root);
    let mut script = String::new();
    script.push_str("echo mxprobe-start; ");
    script.push_str("echo mxprobe-uid=$(id -u); ");
    script.push_str("if ( : > ./mxprobe-write ) 2>/dev/null; then echo mxprobe-cwd=yes; else echo mxprobe-cwd=no; fi; ");
    script.push_str(&format!(
        "if ( : > {} ) 2>/dev/null; then echo mxprobe-state=writable; else echo mxprobe-state=readonly; fi; ",
        crate::util::shell_quote(&state.join("mxprobe-nope").display().to_string())
    ));
    script.push_str(&format!(
        r#"if ( echo done; date +%s ) > "{}" 2>/dev/null; then echo mxprobe-channel=yes; else echo mxprobe-channel=no; fi; "#,
        channel.display()
    ));
    script.push_str("echo mxprobe-end; sleep 8");
    let mut probe_cfg = cfg.clone();
    probe_cfg.harnesses.push(crate::config::Harness {
        name: PROBE_HARNESS.to_string(),
        label: "Sandbox probe".to_string(),
        command: "/bin/sh".to_string(),
        args: vec!["-c".to_string()],
        prompt: "{task}".to_string(),
        brief_args: Vec::new(),
        resume_args: Vec::new(),
    });
    let spawned = match worker::spawn(
        root,
        &probe_cfg,
        tmux,
        SpawnRequest {
            name: name.clone(),
            harness: PROBE_HARNESS.to_string(),
            task: script,
            dir: Some(dir.clone()),
            resume: false,
            fresh: true,
            created: None,
            orchestrator: None,
            parent: None,
            prime_session_file: None,
            prime_session_id: None,
            sandbox: Some(profile.to_string()),
            mx_tools: Some("none".to_string()),
            objective: String::new(),
        },
    ) {
        Ok(spawned) => spawned,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&dir);
            return unlaunched(e);
        }
    };
    let mut output = String::new();
    for _ in 0..15 {
        if let Ok(raw) = worker::tmux_for(&spawned.agent).capture(&spawned.agent.session, 200) {
            output = sanitize_terminal_text(&raw);
            if output.contains("mxprobe-end") {
                break;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    let channel_text = std::fs::read_to_string(&channel).unwrap_or_default();
    let channel_ok = channel_text.lines().next().map(str::trim) == Some("done");
    // A writable `.multiplexeur` is the failure this check looks for; never
    // leave the probe file behind when the profile is misconfigured.
    let _ = std::fs::remove_file(state.join("mxprobe-nope"));
    let uid = output
        .lines()
        .find(|line| line.contains("mxprobe-uid="))
        .map(|line| line.trim().to_string())
        .unwrap_or_else(|| "no probe output".to_string());
    let checks = vec![
        SandboxCheck {
            label: "worker dir writable".to_string(),
            ok: output.contains("mxprobe-cwd=yes"),
            detail: String::new(),
        },
        SandboxCheck {
            label: ".multiplexeur read-only".to_string(),
            ok: output.contains("mxprobe-state=readonly"),
            detail: String::new(),
        },
        SandboxCheck {
            label: "status channel writable".to_string(),
            ok: channel_ok,
            detail: String::new(),
        },
    ];
    let _ = worker::kill(root, tmux, &name, true);
    let _ = std::fs::remove_dir_all(&dir);
    SandboxReport {
        profile: profile.to_string(),
        launched: true,
        detail: uid,
        output,
        checks,
    }
}

/// mx sandbox test [NAME] [--json] — launch a throwaway worker in each profile
/// (or a single NAME) and report what the isolation actually does. It is the
/// command that catches a profile which resolves but cannot start.
fn cmd_sandbox_test(root: &Path, socket_arg: Option<String>, args: &[String]) -> Result<i32, String> {
    let json = args.iter().any(|a| a == "--json");
    let requested = args.iter().find(|a| !a.starts_with("-")).map(|a| a.to_string());
    let cfg = Config::load(root)?;
    let tmux = Tmux::new(&socket_for(&cfg, root, socket_arg));
    if !tmux.available() {
        return Err("tmux is required but was not found in PATH".to_string());
    }
    let names: Vec<String> = match requested {
        Some(name) => {
            if cfg.sandbox(&name).is_none() {
                let available: Vec<&str> = cfg.sandboxes.iter().map(|s| s.name.as_str()).collect();
                let available = if available.is_empty() {
                    "none configured".to_string()
                } else {
                    available.join(", ")
                };
                return Err(format!(
                    "unknown sandbox `{}` (available: {})",
                    util::display_safe(&name, false),
                    util::display_safe(&available, false)
                ));
            }
            vec![name]
        }
        None => {
            let mut names: Vec<String> = cfg.sandboxes.iter().map(|s| s.name.clone()).collect();
            names.sort();
            names
        }
    };
    if names.is_empty() {
        if json {
            println!("[]");
        } else {
            println!(
                "no [sandboxes.NAME] profiles in {}",
                util::display_safe(&project_config_path(root).display().to_string(), false)
            );
        }
        return Ok(0);
    }
    let reports: Vec<SandboxReport> = names
        .iter()
        .map(|name| probe_sandbox(root, &cfg, &tmux, name))
        .collect();
    if json {
        let items: Vec<String> = reports.iter().map(SandboxReport::to_json_line).collect();
        println!("[{}]", items.join(","));
    } else {
        for report in &reports {
            print!("{}", report.human());
        }
    }
    let failed = reports.iter().filter(|report| !report.ok()).count();
    if failed > 0 {
        eprintln!("mx: {} of {} sandbox profile(s) failed", failed, reports.len());
    }
    Ok(if failed == 0 { 0 } else { 1 })
}

fn cmd_log(root: &Path, args: &[String]) -> Result<i32, String> {
    let mut lines = 40usize;
    if let Some(pos) = args.iter().position(|a| a == "--lines" || a == "-n") {
        lines = args
            .get(pos + 1)
            .and_then(|v| v.parse().ok())
            .ok_or("--lines needs a number")?;
    }
    let json = args.iter().any(|a| a == "--json");
    let only_path = args.iter().any(|a| a == "--path");
    let Some(path) = log::candidate(root) else {
        return Err(format!(
            "no log: {} does not exist (run mx init)",
            util::display_safe(&project_state_dir(root).display().to_string(), false)
        ));
    };
    if only_path {
        println!("{}", util::display_safe(&path.display().to_string(), false));
        return Ok(0);
    }
    // A project that never hit a problem has no file yet; that is not an
    // error, it is the answer.
    let entries = log::read_tail(&path, lines).unwrap_or_default();
    if json {
        let items: Vec<String> = entries.iter().map(|l| registry::json_string(l)).collect();
        println!(
            "{{\"path\":{},\"lines\":[{}]}}",
            registry::json_string(&path.display().to_string()),
            items.join(",")
        );
        return Ok(0);
    }
    if entries.is_empty() {
        println!(
            "{}  (empty)",
            util::display_safe(&path.display().to_string(), false)
        );
        return Ok(0);
    }
    for line in &entries {
        println!("{}", util::display_safe(line, false));
    }
    Ok(0)
}

fn cmd_doctor(root: &Path, socket_arg: Option<String>) -> Result<i32, String> {
    let mut problems = 0;
    println!(
        "project     {}",
        util::display_safe(&root.display().to_string(), false)
    );
    println!(
        "config      {}",
        util::display_safe(&project_config_path(root).display().to_string(), false)
    );
    let cfg = match Config::load(root) {
        Ok(cfg) => cfg,
        Err(e) => {
            println!("config      invalid: {}", util::display_safe(&e, false));
            return Err(format!(
                "configuration error: {}",
                util::display_safe(&e, false)
            ));
        }
    };
    let tmux = Tmux::new(&socket_for(&cfg, root, socket_arg));
    if tmux.available() {
        println!(
            "tmux        ok{}",
            if tmux.socket.is_empty() {
                String::new()
            } else {
                format!(" (socket {})", util::display_safe(&tmux.socket, false))
            }
        );
    } else {
        println!("tmux        missing");
        problems += 1;
    }
    for h in &cfg.harnesses {
        let bin = first_token(&h.command);
        let bin = bin.trim().trim_matches('"').trim_matches('\'').to_string();
        let required = h.name == cfg.general.default_harness;
        match which(&bin) {
            Some(path) => println!(
                "harness     {:<8} ok  {}",
                util::display_safe(&h.name, false),
                util::display_safe(&path.display().to_string(), false)
            ),
            None => {
                println!(
                    "harness     {:<8} missing  {} (not installed{})",
                    util::display_safe(&h.name, false),
                    util::display_safe(&h.command, false),
                    if required { ", default harness" } else { "" }
                );
                if required {
                    problems += 1;
                }
            }
        }
        // A harness that is installed but signed out starts a worker that can
        // only ask the user to log in. Report the missing credential file, and
        // never fail doctor for it: the binary is what the launch needs.
        if let Some(check) = crate::harness::HarnessKind::from_name(&h.name).login_check() {
            if check.path.is_file() {
                println!("login       {:<8} ok", util::display_safe(&h.name, false));
            } else {
                println!(
                    "login       {:<8} signed out  {}",
                    util::display_safe(&h.name, false),
                    check.hint
                );
            }
        }
        // Codex stalls on its first shell command when it is launched with an
        // interactive approval policy, and the stall looks like a busy worker.
        // `--no-alt-screen` keeps the scrollback that `capture` and `read`
        // inspect. Warn instead of failing: a user may have a deliberate setup.
        // Aliases such as `codex-fast` are the same UI, so match the kind.
        if !crate::harness::HarnessKind::from_name(&h.name).is_codex() {
            continue;
        }
        // Only `never` runs unattended. `on-request` is exactly the setting
        // that leaves a worker waiting on a prompt, so it must not pass.
        let unattended = h.args.iter().any(|a| a == "--approve-for-me")
            || h.args
                .windows(2)
                .any(|w| matches!(w[0].as_str(), "-a" | "--ask-for-approval") && w[1] == "never");
        if !unattended {
            println!(
                "warning     codex    no approval flag: workers will wait on a prompt (add args = [\"-a\", \"never\"])"
            );
        }
        if !h.args.iter().any(|a| a == "--no-alt-screen") {
            println!(
                "warning     codex    no --no-alt-screen: capture only sees the visible screen"
            );
        }
    }
    for sandbox in &cfg.sandboxes {
        // Profile names and commands come from config and are printed several
        // times below; sanitize once so no path can leak an escape.
        let name = util::display_safe(&sandbox.name, false);
        let command = util::display_safe(&sandbox.command, false);
        match which(&sandbox.command) {
            Some(path) => println!(
                "sandbox     {:<8} ok  {}",
                name,
                util::display_safe(&path.display().to_string(), false)
            ),
            None => {
                println!("sandbox     {:<8} missing  {}", name, command);
                problems += 1;
            }
        }
        match sandbox.network {
            NetworkMode::Shared => {}
            NetworkMode::Isolated => {
                if crate::sandbox::network_isolation_available(&sandbox.command) {
                    println!("sandbox     {:<8} network isolation available", name);
                } else {
                    println!(
                        "sandbox     {:<8} network isolation unavailable; this profile will fail to start",
                        name
                    );
                    problems += 1;
                }
            }
            NetworkMode::Filtered if sandbox.allow_domains.is_empty() => {
                // An empty allowlist is `network = false`.
                if crate::sandbox::network_isolation_available(&sandbox.command) {
                    println!(
                        "sandbox     {:<8} network isolation available (empty allowlist)",
                        name
                    );
                } else {
                    println!(
                        "sandbox     {:<8} network isolation unavailable; this profile will fail to start",
                        name
                    );
                    problems += 1;
                }
            }
            NetworkMode::Filtered => {
                println!(
                    "sandbox     {:<8} filtered network: {} allowlisted domain(s)",
                    name,
                    sandbox.allow_domains.len()
                );
                match crate::sandbox::filter_probe() {
                    Ok(()) => println!(
                        "sandbox     {:<8} filter available (ip + nft, CAP_NET_ADMIN)",
                        name
                    ),
                    Err(e) => {
                        println!(
                            "sandbox     {:<8} filter unavailable: {}; this profile will fail to start",
                            name,
                            util::display_safe(&e, false)
                        );
                        problems += 1;
                    }
                }
            }
        }
    }
    let state = project_state_dir(root);
    println!(
        "state       {}",
        util::display_safe(&state.display().to_string(), false)
    );
    let workers = registry::list(root)?;
    // One snapshot instead of one subprocess per worker.
    let live_sessions: std::collections::HashSet<String> =
        tmux.sessions().into_iter().map(|s| s.name).collect();
    let live = workers
        .iter()
        .filter(|a| live_sessions.contains(&*a.session))
        .count();
    println!("workers      {} tracked, {} live", workers.len(), live);
    if !cfg.general.status_hint {
        println!("hint        status hint disabled");
    }
    if problems > 0 {
        return Err(format!("{} problem(s) found", problems));
    }
    println!("\nEverything is ready.");
    Ok(0)
}

fn find_agent(root: &Path, name: &str) -> Result<Worker, String> {
    if let Some(a) = registry::find(root, name)? {
        return Ok(a);
    }
    if let Some(a) = registry::list(root)?
        .into_iter()
        .find(|a| &*a.session == name)
    {
        return Ok(a);
    }
    let known = registry::list(root)?;
    let hint = if known.is_empty() {
        "no workers exist yet".to_string()
    } else {
        format!(
            "available: {}",
            known
                .iter()
                .map(|a| crate::util::display_safe(&a.name, false))
                .collect::<Vec<_>>()
                .join(", ")
        )
    };
    Err(format!(
        "unknown agent `{}` ({})",
        crate::util::display_safe(name, false),
        hint
    ))
}

/// Use the socket the worker was created on. After the move to one server per
/// project, older workers still live on the shared default server.
fn worker_tmux(agent: &Worker, _current: &Tmux) -> Tmux {
    worker::tmux_for(agent)
}

fn enter_agent(agent: &Worker, _cfg: &Config, tmux: &Tmux) -> Result<i32, String> {
    let target = worker_tmux(agent, tmux);
    if !target.session_live(&agent.session) {
        return Err(format!(
            "session `{}` is gone (start it again with `mx worker restart {}`)",
            util::display_safe(&agent.session, false),
            util::display_safe(&agent.name, false)
        ));
    }
    enter_session(&agent.session, &target)?;
    Ok(0)
}

fn enter_session(session: &str, tmux: &Tmux) -> Result<(), String> {
    if tmux::inside_tmux() {
        tmux.switch_client(session)?;
    } else {
        tmux.attach(session)?;
    }
    Ok(())
}

/// How many lines of a worker's pane the dashboard previews. `App.preview`
/// holds the whole capture and the painter windows it, so this is the depth of
/// scrollback the dashboard offers rather than the size of one screen.
const PREVIEW_CAPTURE_LINES: usize = 600;

fn refresh_statuses(
    root: &Path,
    cfg: &Config,
    tmux: &Tmux,
    workers: &mut [Worker],
) -> Option<String> {
    worker::refresh_statuses(root, Some(cfg), tmux, workers)
}

/// Status refresh without loading the config or querying Prime Agent. Used by
/// list for projects that have no Prime worker, where a broken config must
/// not hide the registry. It still merges the sandbox status channels, so a
/// sandboxed worker's self-report reaches the listing: that needs the real
/// root, not the config, and used to read the wrong directory.
fn refresh_tmux_statuses(root: &Path, tmux: &Tmux, workers: &mut [Worker]) {
    worker::refresh_statuses(root, None, tmux, workers);
}

fn run_tui(root: Option<PathBuf>, tmux: Option<Tmux>) -> Result<i32, String> {
    let root = match root {
        Some(r) => r,
        None => resolve_root(None)?,
    };
    let cfg = Config::load(&root)?;
    let tmux = tmux.unwrap_or_else(|| Tmux::new(&cfg.general.socket));
    if !tmux.available() {
        return Err("tmux is required but was not found in PATH".to_string());
    }
    // After a reboot the tmux server is empty but the state directory is not.
    let mut restore_note = None;
    if cfg.general.restore_on_start {
        match worker::restore(&root, &cfg, &tmux) {
            Ok(items) if !items.is_empty() => {
                let failed = items.iter().filter(|i| i.result.is_err()).count();
                restore_note = Some(if failed == 0 {
                    format!("restored {} worker(s)", items.len())
                } else {
                    format!(
                        "restored {} worker(s), {} failed",
                        items.len() - failed,
                        failed
                    )
                });
            }
            Ok(_) => {}
            Err(e) => restore_note = Some(format!("restore failed: {}", e)),
        }
    }
    let mut workers = registry::list(&root)?;
    let warning = refresh_statuses(&root, &cfg, &tmux, &mut workers);
    let mut app = App {
        root: root.clone(),
        cfg,
        workers,
        selected: 0,
        screen: Screen::Browse,
        preview: String::new(),
        preview_scroll: 0,
        preview_for: String::new(),
        preview_activity: None,
        toast: None,
        orchestrator: worker::orchestrator_session_for_tui(&tmux, &root),
        quit: false,
        size: (0, 0),
        filter: crate::tui::Field::new(""),
        filtering: false,
        log: Vec::new(),
        log_scroll: 0,
        feed: std::collections::HashMap::new(),
        seen: std::collections::HashMap::new(),
    };
    if let Some(note) = restore_note {
        app.toast = Some((note, now_secs()));
    }
    if let Some(warning) = warning {
        app.toast = Some((warning, now_secs()));
    }
    let mut terminal = Terminal::new()?;
    let mut parser = KeyParser::default();
    let return_key = app.cfg.general.return_key.trim().to_string();
    if !return_key.is_empty() && tmux::inside_tmux() {
        if let Err(e) = tmux.bind_return_key(&return_key, &app.orchestrator) {
            app.toast = Some((format!("return key not bound: {}", e), now_secs()));
        }
    }
    // The registry scan and the tmux sweep take tens of milliseconds and used
    // to run inline, stalling input and painting while they did. A helper
    // thread owns them now: the dashboard asks for a refresh and keeps drawing
    // whatever it already has until the answer arrives.
    //
    // One arena, taken before that thread exists: the parse scratch is the only
    // reason a second arena would ever hold pages, and limiting it here keeps
    // the resident set at the single-threaded figure.
    crate::util::limit_malloc_arenas();
    let (request_tx, request_rx) = std::sync::mpsc::channel::<()>();
    // The dashboard hands its previous list back after swapping in a new one,
    // so the next pass can move the records nobody touched instead of reading
    // and parsing them again. The channel is bounded and drained with
    // `try_send`: a stale list is worthless, never a reason to block the UI.
    //
    // The cost is resident memory, and measured: between two refreshes two
    // full record lists are alive, which at 2000 workers is about 1 MB of
    // struct bytes, plus the 192 kB stat memo it feeds in registry.rs. The
    // memo and the boxed record text saved more than the second list costs:
    // measured against a dashboard without any of it (main), this one sits
    // 0.5-1.2 MB lower at 1000 and 2000 records despite the extra list. What
    // it buys is a steady-state pass that parses zero records.
    let (recycle_tx, recycle_rx) = std::sync::mpsc::sync_channel::<Vec<registry::Worker>>(1);
    let (result_tx, result_rx) = std::sync::mpsc::channel::<Result<tui::Refresh, String>>();
    let refresh_thread = {
        let root = root.clone();
        let cfg = app.cfg.clone();
        let tmux = tmux.clone();
        std::thread::spawn(move || {
            let mut previous: Option<Vec<registry::Worker>> = None;
            // Line counts memo, kept here so a pass stats each channel and
            // reads only the bytes appended since the previous one.
            let mut counter = crate::feed::Counter::new();
            while request_rx.recv().is_ok() {
                // Keep only the newest handed-back list; anything older is
                // already superseded.
                while let Ok(list) = recycle_rx.try_recv() {
                    previous = Some(list);
                }
                // The parse scratch for a large registry would otherwise stay
                // resident in this thread's malloc arena between passes.
                let outcome = registry::list_reusing(&root, previous.take()).map(|mut workers| {
                    let warning = refresh_statuses(&root, &cfg, &tmux, &mut workers);
                    let feed = counter.scan(&root, &workers);
                    tui::Refresh {
                        workers,
                        warning,
                        feed,
                    }
                });
                crate::util::release_free_memory();
                if result_tx.send(outcome).is_err() {
                    break;
                }
                // Coalesce whatever piled up while this pass ran.
                while request_rx.try_recv().is_ok() {}
            }
        })
    };
    let mut refreshing = false;
    let mut last_refresh = Instant::now() - Duration::from_secs(10);
    let mut last_preview = Instant::now() - Duration::from_secs(10);
    let mut preview_tick: u64 = 0;
    let mut last_size = (0usize, 0usize);
    let mut last_screen = u8::MAX;
    let mut painted: Option<tui::Frame> = None;
    let mut dirty = true;
    let result = (|| -> Result<i32, String> {
        loop {
            if app.quit {
                break Ok(0);
            }
            // The window size is an ioctl, not a fork: safe to poll every tick.
            let size = terminal.size();
            if size != last_size {
                last_size = size;
                app.size = size;
                // A frame composed for the old geometry says nothing about the
                // cells the terminal still shows after the resize: diffing
                // against it would skip the rows that need rewriting, and the
                // rows outside the new frame would never be touched at all.
                // Clear and forget the cache, so the next paint covers the
                // whole screen.
                terminal
                    .clear_screen()
                    .map_err(|e| format!("cannot clear: {}", e))?;
                painted = None;
                dirty = true;
            }
            // Expire the toast first: it must not keep triggering the
            // refresh path, or the dashboard never goes quiet again.
            if let Some((_, until)) = app.toast.as_ref() {
                if now_secs() > *until + 4 {
                    app.toast = None;
                    dirty = true;
                }
            }
            // Collect an answer first: it is the newest worker list there is,
            // and applying it may itself need a repaint.
            let mut applied = false;
            while let Ok(outcome) = result_rx.try_recv() {
                refreshing = false;
                match outcome {
                    Ok(refresh) => {
                        if let Some(warning) = refresh.warning {
                            log::warning("dashboard", &warning);
                            app.toast = Some((warning, now_secs()));
                        }
                        // Hand the outgoing list to the refresher: it reuses
                        // every record whose file it has not touched, so a
                        // steady-state refresh allocates no worker strings.
                        let old = std::mem::replace(&mut app.workers, refresh.workers);
                        if !old.is_empty() {
                            let _ = recycle_tx.try_send(old);
                        }
                        // Counts arrive with the list they describe: a badge
                        // is a subtraction between these two maps, done at
                        // paint time, so nothing here touches the filesystem.
                        tui::absorb_feed(&mut app, &refresh.feed);
                    }
                    Err(e) => {
                        log::error("dashboard refresh", &e);
                        app.toast = Some((e, now_secs()));
                    }
                }
                applied = true;
                dirty = true;
            }
            // The list handed over by the refresh thread drops its predecessor
            // here, so this is where the old records' pages land. Release them
            // rather than letting the resident set track the largest list the
            // dashboard ever held.
            if applied {
                crate::util::release_free_memory();
            }
            let refresh_due = last_refresh.elapsed() >= Duration::from_secs(2);
            let preview_due = last_preview.elapsed() >= Duration::from_millis(1500);
            if refresh_due && !refreshing {
                if request_tx.send(()).is_ok() {
                    refreshing = true;
                }
                last_refresh = Instant::now();
            }
            if dirty || refresh_due || preview_due {
                if app.selected >= app.workers.len() && !app.workers.is_empty() {
                    app.selected = app.workers.len() - 1;
                }
                // A refresh can drop the selected record or move it out of
                // the active filter's shown set; keep the selection on a
                // visible worker so the preview tracks the list.
                tui::snap_selection(&mut app);
                let target = app.workers.get(app.selected).cloned();
                if let Some(selected_worker) = target {
                    let session = selected_worker.session.clone();
                    let preview_tmux = worker::tmux_for(&selected_worker);
                    let retarget = app.preview_for.as_str() != &*session;
                    if last_preview.elapsed() >= Duration::from_millis(1500) || retarget {
                        // `window_activity` is tmux's own output clock: it
                        // moves when the pane writes and stands still when it
                        // does not, and it reads as absent when the session is
                        // gone. One call therefore answers both "is it alive"
                        // and "would a capture say anything new", which is two
                        // calls fewer than probing and capturing blindly on an
                        // idle worker. Its resolution is one second, so a pane
                        // that wrote twice inside the same second could still
                        // differ from the last capture: re-read on a slow
                        // cadence so the preview can never stay stale.
                        preview_tick += 1;
                        let resync = preview_tick % 4 == 0;
                        match preview_tmux.activity(&session) {
                            None => {
                                app.preview = format!("session {} is not running", session);
                                app.preview_activity = None;
                            }
                            Some(activity) => {
                                let fresh = retarget || resync || app.preview_activity != Some(activity);
                                if fresh {
                                    // Follow mode: a parked view stays on the
                                    // text the reader put it on, so a capture
                                    // arriving under it must not make that text
                                    // jump. Only a view already at the tail
                                    // rides the new output. `after_capture` owns
                                    // that rule so a test can drive it.
                                    let before = tui::preview_len(&app);
                                    match preview_tmux.capture(&session, PREVIEW_CAPTURE_LINES) {
                                        Ok(raw) => {
                                            app.preview = sanitize_terminal_text(&raw);
                                        }
                                        Err(e) => {
                                            app.preview = format!("cannot read session: {}", e);
                                        }
                                    }
                                    if retarget {
                                        app.preview_scroll = 0;
                                    } else {
                                        tui::after_capture(&mut app, before);
                                    }
                                }
                                app.preview_activity = Some(activity);
                            }
                        }
                        app.preview_for = session.to_string();
                        // The preview is showing this worker, so what it has
                        // written is no longer news: clear its badge the way
                        // opening an inbox does.
                        tui::mark_viewed(&mut app, &selected_worker.name);
                        last_preview = Instant::now();
                    }
                } else {
                    app.preview.clear();
                    tui::invalidate_preview(&mut app);
                    // With nothing selected there is no capture to wait for;
                    // leaving the timer stale would keep the loop awake.
                    last_preview = Instant::now();
                }
                dirty = true;
            }
            if dirty {
                let screen = tui::screen_id(&app);
                if screen != last_screen {
                    // An overlay changes what the whole screen means: forget
                    // the cached rows and clear, rather than diffing the old
                    // picture against the new one.
                    last_screen = screen;
                    terminal
                        .clear_screen()
                        .map_err(|e| format!("cannot clear: {}", e))?;
                    painted = None;
                }
                let frame = tui::compose(&app, size.0, size.1);
                let mut out = String::with_capacity(size.0 * 4 + 256);
                tui::paint(&frame, painted.as_ref(), &mut out);
                if !out.is_empty() {
                    terminal
                        .draw(&out)
                        .map_err(|e| format!("cannot draw: {}", e))?;
                }
                painted = Some(frame);
                dirty = false;
            }
            // Block until the terminal has input or the next refresh is due,
            // instead of spinning a fixed poll window. The timeout only caps
            // how long a window resize can go unnoticed; a longer one here
            // would trade CPU for a laggy resize, which is not a trade worth
            // making — `poll` costs nothing while it waits.
            let refresh_in = Duration::from_secs(2)
                .saturating_sub(last_refresh.elapsed())
                .min(Duration::from_millis(1500).saturating_sub(last_preview.elapsed()));
            let mut wait = refresh_in.min(Duration::from_millis(250));
            if refreshing {
                // A result may already be waiting on the channel.
                wait = wait.min(Duration::from_millis(25));
            }
            if let Some((_, until)) = app.toast.as_ref() {
                let toast_in = Duration::from_secs(until + 4)
                    .saturating_sub(Duration::from_secs(now_secs()));
                wait = wait.min(toast_in);
            }
            if !wait.is_zero() {
                terminal.wait_readable(wait);
            }
            let bytes = terminal.read_input();
            if !bytes.is_empty() {
                if bytes == b"\x03" {
                    app.quit = true;
                    continue;
                }
                for key in parser.push(&bytes) {
                    if let Some(action) = tui::handle_key(&mut app, key) {
                        match handle_action(&mut app, &root, &tmux, &mut terminal, action)? {
                            ActionFlow::Continue => {}
                            ActionFlow::Quit => {
                                app.quit = true;
                                break;
                            }
                        }
                    }
                    dirty = true;
                }
            }
        }
    })();
    // Dropping the sender ends the helper's `recv`, so the thread exits before
    // the terminal is restored.
    drop(request_tx);
    drop(recycle_tx);
    let _ = refresh_thread.join();
    terminal.leave_raw();
    result
}

enum ActionFlow {
    Continue,
    Quit,
}

fn handle_action(
    app: &mut App,
    root: &Path,
    tmux: &Tmux,
    terminal: &mut Terminal,
    action: Action,
) -> Result<ActionFlow, String> {
    match action {
        Action::None => Ok(ActionFlow::Continue),
        Action::Quit => Ok(ActionFlow::Quit),
        Action::Open(session) => {
            // Resolve the worker's own socket: a session created before the
            // move to per-project servers lives on the shared one.
            let worker = app
                .workers
                .iter()
                .find(|w| w.session.as_ref() == session.as_str())
                .cloned();
            let target = worker
                .as_ref()
                .map(|w| worker_tmux(w, tmux))
                .unwrap_or_else(|| tmux.clone());
            if !target.session_live(&session) {
                app.toast = Some((
                    format!("{} is not running - press r to restart it", session),
                    now_secs(),
                ));
                return Ok(ActionFlow::Continue);
            }
            if tmux::inside_tmux() {
                target.switch_client(&session)?;
                return Ok(ActionFlow::Quit);
            }
            terminal.suspend();
            let attached = target.attach(&session);
            terminal.resume();
            // tmux leaves its own input behind (mouse reports, a paste
            // marker). Drop it before the dashboard reads keys again, or the
            // next read turns it into commands.
            let _ = terminal.flush_pending();
            if let Err(e) = attached {
                log::error("dashboard attach", &e);
                app.toast = Some((format!("attach: {}", e), now_secs()));
            }
            Ok(ActionFlow::Continue)
        }
        Action::Spawn {
            name,
            harness,
            task,
            sandbox,
            mx_tools,
        } => {
            match worker::spawn(
                root,
                &app.cfg,
                tmux,
                SpawnRequest {
                    name: name.clone(),
                    harness,
                    task,
                    dir: None,
                    resume: false,
                    fresh: false,
                    created: None,
                    orchestrator: None,
                    parent: None,
                    prime_session_file: None,
                    prime_session_id: None,
                    sandbox,
                    mx_tools,
                    objective: String::new(),
                },
            ) {
                Ok(spawned) => {
                    let warnings = spawned.warnings;
                    app.screen = Screen::Browse;
                    app.workers = registry::list(root)?;
                    app.selected = app
                        .workers
                        .iter()
                        .position(|a| a.name.as_ref() == name.as_str())
                        .unwrap_or(0);
                    tui::invalidate_preview(app);
                    let message = if warnings.is_empty() {
                        format!("{} started", name)
                    } else {
                        format!("{} started ({})", name, warnings.join("; "))
                    };
                    app.toast = Some((message, now_secs()));
                }
                Err(e) => {
                    log::error("dashboard spawn", &e);
                    if let Screen::New(form) = &mut app.screen {
                        form.error = Some(e);
                    }
                }
            }
            Ok(ActionFlow::Continue)
        }
        Action::Restart(name) => {
            match worker::restart(root, &app.cfg, tmux, &name, false) {
                Ok(a) => app.toast = Some((format!("{} restarted", a.name), now_secs())),
                Err(e) => {
                    log::error("dashboard restart", &e);
                    app.toast = Some((e, now_secs()));
                }
            }
            app.workers = registry::list(root)?;
            tui::invalidate_preview(app);
            Ok(ActionFlow::Continue)
        }
        Action::Kill(name) => {
            match worker::kill(root, tmux, &name, false) {
                Ok(()) => app.toast = Some((format!("{} closed", name), now_secs())),
                Err(e) => {
                    log::error("dashboard kill", &e);
                    app.toast = Some((e, now_secs()));
                }
            }
            let mut list = registry::list(root)?;
            if let Some(warning) = refresh_statuses(root, &app.cfg, tmux, &mut list) {
                app.toast = Some((warning, now_secs()));
            }
            app.workers = list;
            tui::invalidate_preview(app);
            Ok(ActionFlow::Continue)
        }
        Action::Delete(name) => {
            match worker::kill(root, tmux, &name, true) {
                Ok(()) => app.toast = Some((format!("{} deleted", name), now_secs())),
                Err(e) => {
                    log::error("dashboard delete", &e);
                    app.toast = Some((e, now_secs()));
                }
            }
            let mut list = registry::list(root)?;
            if let Some(warning) = refresh_statuses(root, &app.cfg, tmux, &mut list) {
                app.toast = Some((warning, now_secs()));
            }
            app.workers = list;
            if app.selected >= app.workers.len() && !app.workers.is_empty() {
                app.selected = app.workers.len() - 1;
            }
            tui::invalidate_preview(app);
            Ok(ActionFlow::Continue)
        }
        Action::OpenLog => {
            // Read the tail once, here, and hand the overlay text that is
            // already sanitized: `draw_log` and the scroll keys work on a
            // `Vec<String>` and never touch the file again.
            let lines = match crate::log::candidate(root) {
                Some(path) if path.exists() => match crate::log::read_tail(&path, crate::tui::LOG_LINES)
                {
                    Ok(lines) => lines
                        .iter()
                        .map(|line| sanitize_terminal_text(line))
                        .collect(),
                    Err(e) => vec![format!("cannot read {}: {}", path.display(), e)],
                },
                _ => Vec::new(),
            };
            app.log = lines;
            app.log_scroll = 0;
            app.screen = Screen::Log;
            Ok(ActionFlow::Continue)
        }
        Action::Status(name, status) => {
            match worker::set_status(root, &name, &status) {
                Ok(_) => app.toast = Some((format!("{} {}", name, status), now_secs())),
                Err(e) => {
                    log::error("dashboard status", &e);
                    app.toast = Some((e, now_secs()));
                }
            }
            app.workers = registry::list(root)?;
            Ok(ActionFlow::Continue)
        }
    }
}
