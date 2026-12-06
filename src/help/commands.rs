//! Static help pages for the top-level `mx <command>` pages (everything that
//! is not a `mx worker` subcommand; those live in [`super::worker`] and
//! [`super::spawn`]).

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

pub(crate) const LOCK_HELP: &str = r#"mx lock — a named, N-token advisory lock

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

pub(crate) const INIT_HELP: &str = r#"mx init — write .mx/config.toml and .mx/ORCHESTRATOR.md

An existing valid config is kept. If the file no longer parses, mx saves a
config.toml.invalid backup and writes a fresh one.
"#;

pub(crate) const INSTALL_HELP: &str = r#"mx install claude|codex|prime|pi|omp|freepi|freebuff|fx|jcode|opencode|unharnessed

Writes mx's wiring into that harness's own configuration, so mx works outside
a worker launched by mx: a project .mcp.json for Claude, CODEX_HOME/config.toml
for Codex, the user-level settings.json for Prime, .pi/ for Pi, .pi/mcp.json
plus a free-pi trust entry for free-pi, .agents/mcp.json for Freebuff,
.omp/extensions/ for OMP, the user-level mcp.json for fx, .jcode/mcp.json
for Jcode, opencode.json for OpenCode and .unharnessed/settings.json for
Unharnessed.
"#;

pub(crate) const DOCTOR_HELP: &str = r#"mx doctor — check tmux, harness binaries, login state, host memory and worker state
"#;

pub(crate) const LOG_HELP: &str = r#"mx log — read the project diagnostics log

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

pub(crate) const HISTORY_HELP: &str = r#"mx history — the global audit trail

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

pub(crate) const CONFIG_HELP: &str = r#"mx config — show the project root, the config files and every harness

Prints the project root, the project and global config.toml paths, the default
harness and session prefix, then one row per configured harness with its
label, whether its command is installed and that command.
"#;

pub(crate) const MODELS_HELP: &str = r#"mx models — list the models a harness offers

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

pub(crate) const RESTORE_HELP: &str = r#"mx restore — recreate workers whose tmux session vanished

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
spawn_worker accepts name, task, harness, model, directory, mx_tools
and objective; list_models returns the model names a harness offers, so an
worker can pick one before spawning. spawn_team accepts the same spec-level
arguments plus a workers array and starts the whole team in one call;
max_in_flight and memory_budget_mb stream it instead of starting everyone at
once, and a member may declare its own memory_mb.
read_worker takes inbox: true to read a worker's reports instead of its
terminal, and wait_workers takes an objective or a parent to join a whole
group.
"#;

pub(crate) const MASTER_HELP: &str = r#"mx master — browse every project's workers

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

pub(crate) const DASHBOARD_HELP: &str = r#"mx — the worker dashboard

j/k move, i types into the selected worker's session (esc leaves typing mode),
g/G jump to the first/last worker, enter or o attaches to a session, / filters
the list by name, harness, status or task, enter applies the filter and esc
clears it, ? shows the keys, n creates a worker, r restarts, d marks done, P
pauses, p opens the plugin panels, x closes the session (history stays listed),
X deletes the record permanently, q quits. L opens .mx/mx.log, the dashboard's
own log: pgup/pgdn scroll it a page and home/end jump to the oldest line and
back to the live tail; L, esc or q closes it. It refreshes every two seconds.
"#;

pub(crate) const BACK_HELP: &str = r#"mx back — return to the orchestrator session

Usage:
  mx back [SESSION]

Inside a worker, mx back switches to general.orchestrator_session (or the
MX_ORCHESTRATOR the worker was launched with). The tmux return key does the
same.
"#;

/// Page for `mx orchestrator-prompt`. Its alias `prompt` had none, so
/// `mx help prompt` printed the generic overview while `mx prompt --help`
/// silently ran the command and dumped the notes instead of answering.
pub(crate) const ORCHESTRATOR_PROMPT_HELP: &str = r#"mx orchestrator-prompt — print notes meant for the orchestrator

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

/// Page for `mx plugins`. The manifest is the contract, so the page carries a
/// full example: an agent that cannot see a field cannot use it.
pub(crate) const PLUGINS_HELP: &str = r#"mx plugins — inspect the configured plugins

Usage:
  mx plugins list [--json]
  mx plugins validate <file>
  mx plugins show <name>

A plugin is a manifest at .mx/plugins/<name>/plugin.toml in the project, or
~/.mx/plugins/<name>/plugin.toml for the whole machine; the project scope wins
when both declare the same name. `validate` reads one file without installing
it, `list` prints what is configured and `show` prints one plugin's manifest
values, including a disabled one.

  schema_version = 1
  name = "status-panel"
  kind = "panel"
  description = "one line, shown by mx plugins show"
  command = ["status-panel", "--watch"]
  requires = ["STATUS", "ARGV"]
  enabled = true
  engines = "0.2"
  interval = 30

  [hooks.status]
  status = ["status-panel", "--line"]

Kinds:
  cli      a command mx runs; `command` is its argv
  panel    a read-only surface rendered inside the dashboard
  tool     a wiring/install recipe override for a harness of the same name
  harness  a harness overlay: label, command and args; keeps the driver's resume/model/status source
  hook     a command mx runs at a lifecycle point, such as [hooks.status]

`requires` names the capabilities the plugin needs (`STATUS`, `ARGV`),
`engines` bounds the mx versions it supports and `interval` is the default
refresh in seconds, for a panel only. A hook is a table of argv arrays keyed by
lifecycle point (`status`, `install`, `doctor`, `spawn`, `mcp`). `enabled =
false` hides a plugin from `mx plugins list` without deleting it, and `show`
still prints it.
"#;