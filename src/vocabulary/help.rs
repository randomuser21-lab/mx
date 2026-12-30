//! The static help pages. They answer before any config loads or filesystem
//! access, so a broken project cannot hide the documentation an agent asked
//! for.
//!
//! The pages are hand-wrapped text, one constant per topic. The vocabulary
//! above them lives in one place: [`super::surface`], whose `VERBS`,
//! `GROUPS` and alias fields name every topic, render the index and the alias
//! paragraph, and answer the "did you mean" candidates. This module only
//! resolves a path to a page ([`page_for`], [`flag_page`]) or to the
//! unknown-topic refusal ([`unknown_topic`]), so adding a command is one table
//! row plus one page: no second list can drift out of step.
//!
//! Pure string matching, no I/O: that is the property this module exists for.
//!
//! House style for the text, so the pages stop drifting apart:
//! - UK spelling (`serialised`, `behaviour`), the variety the rest of the tree
//!   already uses.
//! - Backticks around commands, flags and literal values; nothing else is
//!   quoted.
//! - A title is a bare command, an em dash, then an imperative one-liner; the
//!   Usage block below it carries the arguments.
//! - Option items are fragments without a terminal period; full stops belong
//!   to prose paragraphs. Parentheticals use an em dash.
//! - Three canonical placeholders: SECS (seconds), HARNESS (harness name) and
//!   NAME (worker or model name).

/// Where the runtime index goes in [`HELP`] and [`WORKER_HELP`].
const INDEX_MARKER: &str = "<!--MX_INDEX-->";
const ALIASES_MARKER: &str = "<!--MX_ALIASES-->";
const WORKER_INDEX_MARKER: &str = "<!--MX_WORKER_INDEX-->";

/// Where the built-in harness list goes: the comma-separated form inside prose,
/// the `|` form in a usage line that spells the alternatives. Both are filled
/// from [`harness_names`], so `BUILTINS` is the only list of harnesses in the
/// tree; the hand-written ones these replace had already lost `freebuff`.
const HARNESSES_MARKER: &str = "<!--MX_HARNESSES-->";
const HARNESSES_PIPED_MARKER: &str = "<!--MX_HARNESSES_PIPED-->";

/// The registry's built-ins in the two forms a page needs: comma-separated in
/// prose, `|`-separated in a usage line.
pub(crate) fn harness_names() -> (&'static str, &'static str) {
    static NAMES: std::sync::OnceLock<(String, String)> = std::sync::OnceLock::new();
    let (names, piped) = NAMES.get_or_init(|| {
        let names = crate::harness::builtin_names();
        let piped = names.replace(", ", "|");
        (names, piped)
    });
    (names, piped)
}

/// Substitute the harness markers in a page or a usage line. A string with no
/// marker is returned borrowed, so the common path costs two `contains` and no
/// allocation.
pub(crate) fn expand_harnesses(text: &str) -> std::borrow::Cow<'_, str> {
    if !text.contains(HARNESSES_MARKER) && !text.contains(HARNESSES_PIPED_MARKER) {
        return std::borrow::Cow::Borrowed(text);
    }
    let (names, piped) = harness_names();
    std::borrow::Cow::Owned(
        text.replace(HARNESSES_MARKER, names)
            .replace(HARNESSES_PIPED_MARKER, piped),
    )
}

pub(crate) const HELP: &str = r#"mx — workers in isolated harness sessions

Usage:
<!--MX_INDEX-->

Exit codes:
  0  success. An error prints "mx: ..." on stderr and exits 1. Some commands
     also exit 1 after producing their report, when the work the report
     describes did not complete:
  mx worker wait          1 when the timeout is reached with workers still
                             pending, or a seen worker disappeared during
                             the wait (0 on finish, an --idle settle, or a
                             wedged worker reported under errors:)
  mx worker spawn, approve
                          1 when the worker runs but its task could not be
                             typed into the pane
  mx worker broadcast     1 when nothing was delivered
  mx worker spawn-team    1 when no member started, any member failed or did
                             not get its task, or a stream stopped early
                             (members deferred). Under
                             general.default_approve no member starts: all are
                             recorded pending and the exit status is 0
  mx worker submit-result 1 when the recorded result is --fail/--error
                             (the line is still written; --ok exits 0), when
                             the record refused the status, or when the
                             worker's folder is gone
  mx worker prune         1 when a selected worker could not be removed (the
                             others still go)
  mx worker inbox --all, messages --all
                          1 when a channel could not be read (the others are
                             still printed)
  mx doctor               1 when it found problems ("N problem(s) found");
                             warnings alone still exit 0
  mx restore              1 when some workers could not be restored (the
                             report is still printed)
  mx-<verb>               an external `mx-<verb>` on PATH is run as-is, and mx
                           exits with the code it returns (42 stays 42)

Global options:
  --root, -C DIR             project root; --root DIR, -C DIR and --root=DIR
                             are the same. Default: $MX_PROJECT, else the
                             nearest project marker at or above the current
                             directory
  --socket NAME              tmux socket; --socket=NAME is the same. Default:
                             general.socket, then $MX_TMUX_SOCKET (only for
                             the project $MX_PROJECT names), then a
                             per-project name
  --version, -V              print the build identity (before the command
                             only)
  --root and --socket are read before the command. After it they are stripped
  only from commands whose tail carries no free text: after spawn or send they
  are payload, not options.

Paths: the project state directory holds config.toml, objectives/,
workers/ and mx.log. It is the global per-project store under ~/.mx
(MX_STATE_HOME moves it); nothing in `<root>/.mx` is read or written.
`mx config` prints it, and `mx log --path` and `mx feedback path` print the
file each command reads. `mx config --help` lists every configuration key and
environment variable.

Project folder gone? `mx --root DIR worker list` still finds its workers, and
so do the commands that read, stop or remove one.

Examples:
  mx worker spawn --name auth --harness claude --task "Audit the auth flow"
  mx worker spawn --name tests --harness codex --task "Add tests for parser.rs"
  mx objective write de-risk-mx "Harden the spawn path" --force
  mx worker spawn --name api --objective de-risk-mx --task "Audit spawn"
  mx worker open auth

<!--MX_ALIASES-->

A bare `mx worker` is `mx worker list`. A verb mx does not know falls back to
an executable `mx-<verb>` on PATH, so `mx foo` runs `mx-foo`, with MX_PROJECT
and MX_TMUX_SOCKET set to the project and the socket mx resolved.

Every command answers `--help` (`mx worker spawn --help`) anywhere before the
first free-text argument: `mx worker list --json --help` prints the list page,
and `mx worker send NAME --help` asks for this page instead of typing it into a
pane. Inside a flag value, a task or a message it is payload text. `mx help
COMMAND` prints the same page, and `mx help help` prints this overview.
"#;

pub(crate) const OBJECTIVE_HELP: &str = r"mx objective — list, show, write and remove a team's shared goal

Usage:
  mx objective list [--json]         list objectives and how many workers share them
  mx objective show NAME             print one objective's document
  mx objective write NAME [--stdin] [--force|-f] [--] [TEXT...]
                                     create it; --force replaces an existing one
  mx objective rm NAME               delete the document (workers keep the slug)

An objective is a slug plus one Markdown file, <slug>.md in the objectives
directory of the project state directory (`mx config` prints that directory).

`mx worker spawn --objective NAME` records the slug on the worker and folds the
document into its brief, so every worker of a team starts from the same text
instead of from a task string repeated by hand. The file is written by the
orchestrator and read at spawn time: rewriting it does not change a team that is
already running. The slug is lowercased, accented letters are folded to ASCII,
non-alphanumerics become dashes, a name longer than 40 characters is truncated
and hashed, and an empty name becomes `worker`. `--objective` accepts any
spelling of the same name. `--stdin` reads the document from standard input and
ignores any TEXT words given with it. After `--` every word is NAME or TEXT, so
a goal can start with a dash or quote `--force`.

A brief carries the first 2000 characters of the document and points at the file
for the rest: `write` warns when yours is longer.
";

pub(crate) const FEEDBACK_HELP: &str = r#"mx feedback — report problems and read the machine-wide feedback box

Usage:
  mx feedback report --feedback TEXT [--context TEXT] [--stdin]
  mx feedback submit ...          alias of report
  mx feedback list [--json] [--limit N] [--project DIR]
  mx feedback ls ...              alias of list
  mx feedback prune (--before DATE | --worker NAME | --project DIR) [--dry-run] [--json]
  mx feedback path

`mx feedback report` appends one JSON line to a single file on this machine.
Reports from every project land there, so they survive a worktree being
removed. Each line carries what
went wrong, the context the worker supplied, and the worker, parent, project,
session and harness mx already knows.

Options for report:
  --feedback TEXT   what went wrong (required unless --stdin); --message TEXT
                    is an alias for the same value
  --context TEXT    what the worker had at the time: task, files, error, attempt
  --stdin           read --feedback from standard input (multiline allowed);
                    exclusive with --feedback/--message (giving both is an error)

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
feedback.jsonl.1 is never touched. Only the orchestrator prunes or reads the
box back: `list`/`ls` and `path` carry the same gate, so a worker may
report, never read or erase what other projects filed.

The file is $XDG_DATA_HOME/mx/feedback.jsonl, or
~/.local/share/mx/feedback.jsonl. `mx feedback path` prints the exact
path and MX_FEEDBACK_FILE overrides it. This channel is always available, even
to a worker whose harness misbehaves.
"#;

pub(crate) const INIT_HELP: &str = r"mx init — write the project config and ORCHESTRATOR.md

Writes config.toml and ORCHESTRATOR.md into the project state directory
(`mx config` prints that directory). Files that exist are kept.

In the new config.toml every setting is a comment: the file changes nothing
until you uncomment a line, and mx keeps following its own defaults.

A project config that does not load is saved as config.toml.invalid (then
config.toml.invalid.1, .2, ...: no backup is overwritten) and a fresh one is
written. A broken *global* config is not repaired: mx says which file it is and
exits 1.
";

pub(crate) const INSTALL_HELP: &str = r"mx install — write the project's mx instructions block

Usage:
  mx install [HARNESS]

Writes or updates the mx instructions block of the project: `<!-- mx:begin -->`
in AGENTS.md, or in CLAUDE.md for Claude Code. Nothing else is written — no
server configuration, no harness-specific directory, no extension.

There is nothing harness-specific left to install: a worker is controlled from
the CLI alone (`mx worker spawn`, `mx worker wait`, `mx worker inbox NAME`,
`mx worker submit-result`), so every built-in reads the same block. The harness
argument therefore picks the *file*, not an integration:

  mx install           AGENTS.md — what every harness but Claude Code reads
  mx install claude    CLAUDE.md — Claude Code's project memory file

A name mx does not ship is refused, so a typo cannot look like a successful
install. Re-running it updates the block in place and keeps the rest of the
file: the text outside `<!-- mx:begin -->`/`<!-- mx:end -->` is yours. A file
with a missing, repeated or misplaced marker is refused, with the line numbers,
and left alone. A symlink (CLAUDE.md -> AGENTS.md) is followed.

The read-modify-write of the file is serialised by a lock in the project state
directory, so two installs running at once cannot lose each other's block and
nothing else is left in the repository.
";

pub(crate) const DOCTOR_HELP: &str = r"mx doctor — check tmux, harness binaries, login state, host memory and worker state

Usage:
  mx doctor

Prints the checks, then exits 0 when everything is ready. Warnings — a
signed-out login, a tmux older than 2.6, a Codex launched with an approval
prompt, a `<root>/.mx/config.toml` that is no longer read, workers still running
for a deleted project — are reported and still leave the exit status at 0.
Problems are not: a missing tmux or a missing default-harness binary makes it
fail, after printing the report, with exit code 1 and N problem(s) found. A
config that does not parse fails earlier with the configuration error and no
report.

The login line looks for the file the harness keeps its credentials in. It does
not prove that they work. OpenCode has a line only when that file is found: it
can also be signed in through environment variables.
";

pub(crate) const LOG_HELP: &str = r#"mx log — read the project diagnostics log

Usage:
  mx log [--lines|-n N] [--json] [--path]

Every failure mx reports — a command that exits non-zero, a warning from a
spawn or an inbox read, a dashboard action that did not stick — is appended
to mx.log in the project state directory (`mx log --path`
prints the exact path), one line per event:

  2026-11-15T14:57:06Z pid=4242 v=0.1.0 error spawn tmux ... cmd=worker spawn

The file rotates to mx.log.1 at 1 MiB, so the newest problems are always the
ones present. The log is written only when the project state directory already
exists.

  --lines, -n N (default 40)  how many trailing entries to print
  --json                      {"path": ..., "lines": [...]}
  --path                      print the log file path only
"#;

pub(crate) const DOCS_HELP: &str = r"mx docs — print the documentation compiled into mx

Usage:
  mx docs [TOPIC|all]
  mx --docs [TOPIC|all]     the same command, for a prompt that teaches a flag

The text is baked into the binary, so it answers from any project, in a
directory with no config and no mx state, and with no network. That is what
makes it usable by a worker launched by mx: a worker sees only mx, not the
repository the docs live in.

  agents          how to drive mx: every command, the channels, the contracts
  architecture    the module map, the data flow and where to change what
  dev-workflow    the feature loop: worktree, forge, tests, cleanup
  sharp-edges     the invariants that bite: tmux, statuses, slugs, placeholders
  all             every topic, one after another

With no topic it prints `agents`; `mx docs list` prints one line per topic.
A topic that does not exist is refused with the list, never answered with an
empty page.
";

pub(crate) const CONFIG_HELP: &str = r#"mx config — show the project root, the config files and every harness

Prints the project root, the project and global config.toml paths, the state
directory, the default harness and session prefix, then one row per configured
harness with its label, whether its command is installed and that command. When a
file does not load, it still prints the paths, then the error.

Two files are read, both optional: the global one, then the project one, which
wins. An unknown section, key or placeholder is an error.

[general]
  default_harness        harness of a spawn that names none ("claude")
  session_prefix         start of every tmux session name ("mx-")
  socket                 tmux socket name ("": one per project)
  orchestrator_session   session `mx back` returns to ("": the one that spawned)
  return_key             prefix key that returns there ("O"; "" binds none)
  status_hint            name that key in the status bar of a session (true)
  brief                  give each worker the mx brief (true)
  brief_extra            text added to the brief ("")
  max_depth              how deep workers may spawn workers (4)
  restore_on_start       run `mx restore` with the dashboard (false)
  default_approve        every spawn waits for `mx worker approve` (false)
  approve_timeout_secs   deny a request nobody answers (0: never)
  turn_retry_max         looks at a failed provider turn before `error` (3)
  turn_retry_backoff_ms  delay before the next look; doubles, at most 30 s (1000)
  idle_timeout_secs      show a quiet running worker as `waiting` (0: never)
  theme                  background the dashboard's colours are for: "dark",
                         "light", or "auto", which asks COLORFGBG ("auto")

[notifications]
  on_worker_finish       command run when a worker finishes (see
                         `mx worker watch --help`)

[harnesses.NAME] — a built-in, or your own (then `command` is required)
  label, command, args, enabled
  prompt                 how the task is passed ("{task}")
  brief_args             how the brief is passed
  model_args             how `--model` is passed
  resume_args            how a restart continues the conversation
  models, models_command, models_json_key, models_column, models_skip_lines
                         see `mx models --help`

Placeholders in args, prompt, brief_args, model_args and resume_args: {name}
{task} {dir} {root} {session} {orchestrator} {parent} {brief} {model} {home}
{uid} {runtime} {objective} {objective_text}.

Environment variables read:
  MX_STATE_HOME          state directory (~/.mx)
  XDG_CONFIG_HOME        holds mx/config.toml, the global file (~/.config)
  XDG_DATA_HOME          holds mx/feedback.jsonl (~/.local/share);
                         MX_FEEDBACK_FILE names that file itself
  MX_PROJECT             project root, unless --root is given
  MX_TMUX_SOCKET         tmux socket, for the project MX_PROJECT names
  MX_ORCHESTRATOR, MX_AGENT, MX_WORKER, MX_PARENT
                         set by mx in every worker: who it is, who asked for it
  XDG_RUNTIME_DIR        the {runtime} placeholder
  TMUX, TMUX_TMPDIR      which tmux server this terminal is on
  CLAUDE_CONFIG_DIR, CODEX_HOME, FREEBUFF_CONFIG_DIR,
  UNHARNESSED_CODING_AGENT_DIR
                         where that harness keeps its files
  NO_COLOR               no colours in the dashboard, when not empty
  COLORFGBG              background of the terminal, when general.theme is "auto"
  COLUMNS, LINES         dashboard size, when the terminal does not tell
"#;

pub(crate) const MODELS_HELP: &str = r#"mx models — list the models a harness offers

Usage:
  mx models [HARNESS] [--json]

Prints the model names for HARNESS (default: general.default_harness), one per
line. The list comes from the harness's models_command when it has one, else
from its static models list. A command that fails or takes more than 30 seconds
is a warning and the static list is printed; without one it is an error.

  [harnesses.claude]
  model_args = ["--model", "{model}"]      # how to pin a model at spawn
  models = ["sonnet", "opus", "haiku"]     # static names for mx models
  models_command = ["some-cli", "models"]  # or ask the harness itself
  models_json_key = "selector"             # when that command prints JSON
  models_column = 2                        # ... or the name's column in a table
  models_skip_lines = 1                    # table header rows to drop first

  [harnesses.freebuff]
  enabled = false                          # hide a harness you do not use

models_json_key collects that object key from the command's JSON output, in
document order (OMP: `omp models --json`). `enabled = false` removes a harness
from spawn, restart, `mx models` and `mx doctor`. The default harness cannot be
disabled: set general.default_harness to another one first.
models_column reads that 1-based whitespace-separated field from each line, and
models_skip_lines drops that many leading lines (a header row). Both are
ignored when models_json_key is set.
Pin a model with `mx worker spawn --model NAME`; a harness without model_args
refuses the flag instead of ignoring it.
"#;

pub(crate) const RESTORE_HELP: &str = r"mx restore — recreate workers whose tmux session vanished

Only running, waiting and exited workers are recreated; done, error, paused,
pending, denied and killed records are skipped, and sessions that are still
alive are left untouched. Parents are restored before their children, so the
dashboard tree is rebuilt in order. Set general.restore_on_start to run it with
the dashboard.

A worker resumes its conversation when its harness can, and otherwise gets its
task again, with a warning: `mx docs agents` has the table. Two restores never
run at once: the second one waits, then finds nothing left to do. A worker whose
launch began less than a minute ago is named as still starting and left alone.

If mx was killed in the middle of a launch, the worker can be left with an empty
session. `restore` sees a live session and skips it: use `mx worker restart NAME`.
";

pub(crate) const DASHBOARD_HELP: &str = r"mx tui — open the worker dashboard

Keys:
  j/k, up/down   move the selection
  g/G            jump to the first/last worker
  i              type into the selected worker's tmux session (esc leaves
                 typing mode)
  enter, o       attach to the selected worker's tmux session
  /              filter the list by name, harness, status or task; enter
                 applies the filter and esc clears it
  n              create a worker
  r              restart the selected worker (asks first; it resumes its
                 conversation when the harness can)
  d              mark it done
  P              pause it
  x              close its tmux session, history stays listed (asks first; a
                 worker with descendants takes them along and needs a `y`)
  X              delete the record permanently (asks first; enter dismisses)
  L              open the project diagnostics log: pgup/pgdn scroll it a page,
                 home/end jump to the oldest line and back to the live tail;
                 L, esc or q closes it
  ?              show the keys
  q, ctrl-c      quit; while a spawn, a restart or a kill is still running
                 the first one warns and the second one leaves it half done

The dashboard refreshes every two seconds. When nothing changes it slows down,
to 10 and then 30 seconds; any key brings the two seconds back.

The colours are made for a dark background, or for a light one when the terminal
says so in COLORFGBG. Many terminals do not, and inside tmux the variable can be
out of date: set general.theme to `light` or `dark` then. NO_COLOR turns the
colours off.
";

pub(crate) const BACK_HELP: &str = r"mx back — return to the orchestrator session

Usage:
  mx back [SESSION]

SESSION names the tmux session to return to. Without one, `mx back` switches to
general.orchestrator_session, or to the MX_ORCHESTRATOR the worker was launched
with when the config names none (the config wins over the environment). The
session is looked for on the project's tmux server, then on the one this
terminal is on, then on the default one. The tmux prefix key plus
general.return_key (default `O`) does the same.
";

/// Page for `mx orchestrator-prompt`. Its alias `prompt` had none, so
/// `mx help prompt` printed the generic overview while `mx prompt --help`
/// silently ran the command and dumped the notes instead of answering.
pub(crate) const ORCHESTRATOR_PROMPT_HELP: &str = r"mx orchestrator-prompt — print notes meant for the orchestrator

Usage:
  mx orchestrator-prompt
  mx prompt                  alias

Prints the delegation notes mx would give your orchestrator session: how to
spawn workers, how to read them back, where to find the supervision playbook
(`mx orchestrator-skill`), and what the dashboard shows. `mx init` writes the
same text to ORCHESTRATOR.md in the project state directory.
";

/// Page for `mx orchestrator-skill`. Unlike a harness skill, this text ships
/// inside the binary: Claude, Codex, Pi, OMP, free-pi, `OpenCode` and Unharnessed agents
/// all read the same playbook from the same command.
pub(crate) const ORCHESTRATOR_SKILL_HELP: &str = r"mx orchestrator-skill — print the orchestrator supervision playbook

Usage:
  mx orchestrator-skill
  mx orchestrator-skill --checklist
  mx supervision                     alias

Prints the playbook for supervising mx workers: one concern per worker,
shallow lead hierarchy, a scoped wait instead of polling, steering with
messages and results read from the inbox. The text is
compiled into mx, so it is available in every harness and every project,
with no harness-specific skill file to install. `--checklist` prints the
deeper reference (delegation, failure recovery, anti-patterns).
";

/// Worker overview: `mx worker --help` and `mx help worker`. A named
/// subcommand has its own page; an unknown one is refused, not answered with
/// this one.
pub(crate) const WORKER_HELP: &str = r"mx worker — manage workers in their own tmux sessions

Usage:
<!--MX_WORKER_INDEX-->

Run `mx worker <subcommand> --help` for one command's options.
";

/// The page an agent reads before spawning. It must list every option the
/// parser accepts: the generic index here is what sent agents into mx's
/// source tree to find out whether a flag exists.
pub(crate) const WORKER_SPAWN_HELP: &str = r#"mx worker spawn — start a worker in its own tmux session

Usage:
  mx worker spawn [--name NAME] [--harness HARNESS] [--task TEXT] [-d DIR]
                  [--model NAME]
                  [--objective NAME] [--open]
                  [--approve] [--no-approve] [--approve-timeout SECS]

Options:
  --name, -n NAME      worker name, unique in this project (max 48
                       characters); generated when omitted
  --harness, -H HARNESS
                       configured harness name; defaults to
                       general.default_harness; `mx config` lists what is
                       configured (see Built-ins below)
  --task, -t TEXT      the work to do; also accepted as the first free
                       argument. Empty opens the harness interactively
  --dir, -d DIR        working directory (default: the project root)
  --model, -m NAME     pin the model this worker runs, e.g. sonnet or opus.
                       The flag is placed where the harness's model_args
                       template says, and kept on the record so a restart
                       relaunches the same model. `mx models HARNESS` lists
                       what a harness offers. A harness with no model_args
                       rejects the flag instead of dropping it
  --objective, -O NAME shared objective this worker belongs to. The slug goes
                       on the record and the objective's document is folded
                       into the brief, so a whole team starts from the same
                       goal. `mx objective --help` writes and lists them
  --open               attach to the new session after starting it. A worker
                       left `pending` by --approve (or general.default_approve)
                       has no session yet, so --open does nothing
  --approve            record the worker and stop: the harness starts only
                       after `mx worker approve NAME`. The request is visible
                       in `mx worker list` as `pending`, and the inbox is not
                       consumed until it is approved. This is a help, not a
                       security barrier: a worker can approve its own request
  --no-approve         the opposite, for a project that sets
                       general.default_approve = true and wants one spawn
                       without a human
  --approve-timeout SECS
                       deny the request if nobody answers within SECS seconds.
                       Leaving the flag out uses general.approve_timeout_secs;
                       an explicit 0 means wait forever. Only a spawn that is
                       actually pending has a deadline, so without --approve (or
                       default_approve) the flag is refused instead of stored
                       and ignored. The request expires when an mx command
                       next looks at the workers, not on a timer

Built-ins: <!--MX_HARNESSES-->.

Exit status is 1 when the harness started but its task could not be typed into
the pane: the worker is kept, and the message says how to send the task.

Examples:
  mx worker spawn --name auth --harness claude --task "Audit the auth flow"
  mx worker spawn --name api --objective de-risk-mx --task "Harden the spawn path"
  mx worker spawn --name migrate --approve --task "Run the migration"
  mx worker approve migrate        # then, and only then, it starts
  mx worker deny migrate "not now"

Afterwards:
  mx worker list --json    machine-readable state
  mx worker capture auth   what its terminal shows now
  mx worker wait auth      block until it finishes
"#;

pub(crate) const WORKER_SPAWN_TEAM_HELP: &str = r#"mx worker spawn-team — start several workers from one spec

Usage:
  mx worker spawn-team --file SPEC.json [--open]
                       [--approve|--no-approve]
                       [--max-in-flight N] [--memory-budget MB]
                       [--stream-timeout SECS] [--close-done]
  mx worker spawn-team SPEC.json

The spec is a plain JSON object, so a team a worker describes can be replayed
by hand and a team written by hand can be handed back unchanged:

  {
    "objective": "de-risk-mx",
    "directory": "/path/to/tree",
    "harness": "omp",
    "max_in_flight": 4,
    "memory_budget_mb": 15800,
    "stream_timeout_secs": 600,
    "workers": [
      {"name": "spawn-audit", "task": "Audit the spawn path", "harness": "omp", "model": "opus"},
      {"name": "protocol", "task": "Check the report channel"}
    ]
  }

Only "workers" is required; each member needs a "name" and a "task". A team
is at most 512 members: a larger spec is refused before anything starts. A
top-level "harness" is the default for every member that names none (a
member's own "harness" wins; with neither, general.default_harness). The
top-level budget keys are "max_in_flight", "memory_budget_mb" and
"stream_timeout_secs"; the --max-in-flight, --memory-budget and
--stream-timeout flags override the spec. A member may set its own "model"
(pinned on that member's harness command line, refused when the harness config
has no model_args). A member may also declare "memory_mb", the memory it expects to
use; the streaming budget reads it.

Streaming:
By default every member starts, 8 at a time. --max-in-flight N (spec key
"max_in_flight") and --memory-budget MB (spec key "memory_budget_mb") turn
the batch into a stream: members start in spec order, at most N at a
time, and only while the memory the members declare adds up to MB. As a member
finishes (or its session dies) the next one takes its place. Its memory counts
until its process ends: a harness that waits at its prompt after its report
still uses it. Close it with `mx worker kill NAME`, or pass --close-done (spec
key "close_done": true), which closes the session of each `done` member while
others wait to start. When only finished members hold the memory, the stream
stops after two minutes. A member that declares no memory_mb is assumed to cost
an even share of the budget, so --memory-budget alone runs one member at a time
unless members declare their own footprint.

The call returns once, with one report, as soon as the last member is launched:
it does not wait for the work. --stream-timeout SECS (default 3600) is the time
for the whole launch, not per member: when it passes, the stream stops and the
members that never started are listed in "deferred". A team that was never fully
started exits 1.

Budget values are whole numbers: anything else is refused by name, on the
command line and in a spec file. In a spec file null and 0 mean "not set"; the
flags refuse 0, leave them out instead. --stream-timeout is clamped to
1..86400 seconds.

Every member is checked before the first tmux session starts, so a bad name, a
repeated name, two names that map to the same session, an unknown or missing
harness, or a task too long to launch fails the whole call and starts nothing.
tmux sessions cannot be rolled back, so a failure after that point leaves the
earlier members running; the report names exactly which ones.

The report is one JSON object on stdout:

  {"created":[{"name":…,"session":…,"harness":…}],       plus "undelivered":…
                                when the task never reached the pane
   "failed":[{"name":…,"error":…}],
   "warnings":[{"name":…,"warning":…}],
   "deferred":["name",…]}       only when a stream stopped early

With approval on (--approve, or general.default_approve = true) nothing is
launched: every member is recorded `pending` and listed in `created`, the
streaming budget is dropped, and the exit status is 0. --no-approve forces
launch on even when general.default_approve is true. Approve pending members
with `mx worker approve NAME`.

Exit status is 0 when every member either started or was recorded `pending`
for approval. It is 1 when no member started, when any member failed after
preflight (even if the others started) or started without its task, or when a
stream stopped early and left members deferred.

Options:
  --file, -f PATH      path to the JSON spec
  --open               attach to the first created session
  --max-in-flight N    at most N members running at once
  --memory-budget MB   declared memory the open members may add up to
  --stream-timeout SECS  seconds the whole launch may take (default 3600)
  --close-done         close the session of a done member to make room

Afterwards:
  mx worker list --objective de-risk-mx     the team and its statuses
  mx worker wait --objective de-risk-mx     block until the team is done
  mx objective show de-risk-mx              the goal they started from
"#;

pub(crate) const WORKER_LIST_HELP: &str = r"mx worker list — list workers in this project

Usage:
  mx worker list [--json] [--name|-n NAME] [--objective|-O NAME]

Without --json: one line per worker (name, harness, status, age, task).
With --json: an array with every field per worker: name, harness, task, dir,
session, created, updated, status, orchestrator, parent, depth, socket,
has_outbox, objective, model, health, idle and last_output_secs.
--name, -n NAME keeps only that worker, and says so when no record carries the
name instead of printing an empty table: it is the one-record read, so
`mx worker list --name NAME` answers what `mx worker status NAME` reads.
--objective, -O NAME keeps only the workers of that team; a filter that matches
nothing says which filter matched nothing.
This reads the whole project, from anywhere, inside a worker included: it is
the view an orchestrator needs to avoid spawning a duplicate. `worker children`
is the one read that is scoped, to the caller's own subtree.

health is `ok`, `stalled` (the pane is alive but its harness has not written
for three minutes), `error` (the pane's tail names a cause that will not
recover: a 404 naming a model, an unreachable provider, a read-only mount, an
exhausted quota) or `unknown` (nothing has looked at tmux yet).
last_output_secs is how long ago the pane last wrote, or null. health never
changes status: a wedged harness still reads `running`.
";

pub(crate) const WORKER_CHILDREN_HELP: &str = r"mx worker children — list the workers below a parent

Usage:
  mx worker children [NAME] [--json] [--depth|-D N]

Prints the workers whose parent is this session (MX_AGENT, or MX_WORKER), or the
worker NAME when one is given. The orchestrator is not a worker, so it has to
give NAME.
--depth, -D N walks N parent hops down, so --depth 2 includes grandchildren;
1 is the direct children and the default.

Inside a worker, naming a worker outside its own subtree is refused as out of
range, and a caller with no resolvable identity at all is an error.

--json prints the same records as `mx worker list --json`. A worker may read
its own subtree and nothing above it.
";

pub(crate) const WORKER_OPEN_HELP: &str = r#"mx worker open — attach to the worker's tmux session

Usage:
  mx worker open NAME [--print|--json]

Attaching needs a terminal and a live session, so a caller with no tty (an
agent, a script) has nothing to attach with and tmux's own error is the only
answer it gets. --print writes the worker's session name and tmux socket, one
per line, so that caller can attach through its own client; --json writes
{"name","session","socket"}. A worker whose session is gone refuses the attach:
restart it with `mx worker restart NAME` first, which is refused for a worker
still waiting for approval.

Use `mx back` inside a worker to return to the orchestrator session.
"#;

pub(crate) const WORKER_SEND_HELP: &str = r"mx worker send — type a message into a worker

Usage:
  mx worker send NAME TEXT

`send` parses no options: TEXT is everything after the name, dashes included.
A leading `--name` is therefore refused as an option that does not exist rather
than read as a worker name, and `--` before the name forces the reading
(`mx worker send -- -weird-name hi`).

TEXT is sent as keys followed by enter, so it can answer a harness that is
waiting on a prompt. Sends to one pane are serialised by a per-pane lock
and addressed to the located pane incarnation (pane_id), re-verified before
typing and after the composer check; a lock failure is an error with nothing
sent, and an incarnation change is an error rather than a delivery to the
successor pane. If the text is still parked in the composer after a
re-submit, the send is reported as not confirmed delivered (it may still be
sitting there) instead of as a success.

A message to a worker that is done, error or paused reopens it as `running`: it
can then submit a second result, and `mx worker wait` waits for that one. The
status changes before the text is typed, and changes back if the text does not
arrive. `mx worker broadcast` delivers to such a worker too, but never reopens it.
";

pub(crate) const WORKER_CAPTURE_HELP: &str = r"mx worker capture — read a worker's terminal

Usage:
  mx worker capture NAME [--lines|-n N] [--json]

--lines, -n N (default 80) limits how much scrollback is read. The capture still
works after the harness exits: remain-on-exit keeps the final output visible.
--json returns name, session, status and output. Any worker of the project can be
read, from anywhere.
";

pub(crate) const WORKER_INBOX_HELP: &str = r#"mx worker inbox — read what a worker wrote to its outbox

Usage:
  mx worker inbox [NAME] [--all] [--json] [--since CURSOR] [--reset]

A worker appends one JSON value per line to its
<dir>/sandbox/<name>/OUTBOX.jsonl. The inbox returns the complete lines that
appeared since this reader's last committed read. The cursor is keyed by
(emitting worker, reader) and stored in the workers directory of the project
state directory (`mx config` prints it): the legacy (orchestrator) reader keeps
<stem>.inbox.cursor, a named resolved-caller reader gets
<stem>.inbox.<reader-stem>.cursor, so two parents reading the same worker
advance independently. Delivery is at-least-once, never
exactly-once: the cursor is committed only after the lines are printed and
flushed, so a crash between delivery and commit replays those lines on the
next read by the same reader.

  --all     every worker in your subtree that has an outbox; --json returns a dict per
            worker. One that cannot be read gets an "error" key, the others are
            still returned, and the command exits 1
  --json    machine-readable output
  --since   replay from a cursor without moving the stored one
  --reset   start over from the beginning

Inside a worker, NAME defaults to that worker's own outbox, and both --all and
NAME stop at its subtree: its own reports and its descendants' reports. A
sibling or an uncle is refused by name, with the names that are in range.
--since cannot be combined with --all, a name cannot be combined with --all,
and --since and --reset both choose a starting point: give only one of them.
The orchestrator (no worker identity) reads every worker, as before.

A half-written line (no newline yet) waits. A malformed line comes back with
"json": null and raises "skipped". A missing file reads as empty, and a
truncated one resets the cursor with a warning.
"#;

pub(crate) const WORKER_MESSAGES_HELP: &str = r#"mx worker messages — read what callers messaged a worker

Usage:
  mx worker messages [NAME] [--all] [--json] [--since CURSOR] [--reset]

Every message `mx worker send` delivers to a
worker is appended to <stem>.messages.jsonl in the workers directory of the
project state directory, one JSON line per message:
{"kind":"message", "ts":..., "from":..., "to":..., "text":...}.
This reads that log back. The cursor discipline is the inbox's, per reader
and at-least-once: a plain read advances this reader's stored position
(<stem>.messages.cursor for the legacy reader,
<stem>.messages.<reader-stem>.cursor for a named one) only
after delivery, so a crash between delivery and commit replays the lines
for the same reader; --since replays from a cursor without consuming,
--reset starts over.

  --all     every worker in your subtree that has a message log; --json returns a dict per worker
  --json    machine-readable output
  --since   replay from a cursor without moving the stored one
  --reset   start over from the beginning

Inside a worker, NAME defaults to that worker's own log, and both --all and NAME
stop at its subtree, exactly like the inbox: a sibling's or an uncle's log is
refused by name, with the names that are in range. The same combinations are
refused as in the inbox: --since with --all, a name with --all, and --since
with --reset.

A failed send writes nothing: the log records deliveries, not intents. Inside
a worker the read is confined to that worker's subtree, exactly like the
inbox.
"#;

pub(crate) const WORKER_BROADCAST_HELP: &str = r#"mx worker broadcast — send one message to every live worker of a scope

Usage:
  mx worker broadcast --objective NAME TEXT
  mx worker broadcast --parent NAME TEXT

--objective addresses every live worker spawned for that objective;
--parent addresses every live direct child of that worker. Give one scope:
if both are given --objective wins. There is no `-O`
alias on this verb (unlike `wait`, `list` and `spawn`): `-O` in option
position is refused as an unknown option. The caller and its ancestors are never targets (run
from a worker, its whole caller chain is excluded; the orchestrator's
plain CLI, with no resolved caller name, excludes nothing). A scope that
matches nothing is an error, exactly as `mx worker wait` refuses one. Dead
workers are reported as "NAME: not running" in the Failed list instead of
being skipped. A lock failure, an incarnation change, or a text still parked in
the composer after re-submit likewise lands in Failed:, not Delivered:.
The per-worker sends run concurrently (at most 8 at a time), so a
wide fan-out does not pay the per-message Enter gap serially.

The report is "Delivered to: ... Failed: ..."; exit code 1 when nothing was
delivered. Every caller may broadcast; being a worker only removes the caller
chain from the targets.
"#;

pub(crate) const WORKER_STATUS_HELP: &str = r"mx worker status — read or update a worker's status

Usage:
  mx worker status NAME           read one worker's status, harness and health
  mx worker status                inside a worker: read this worker's status
  mx worker status NAME STATE     running|waiting|done|error|paused
  mx worker status STATE          from inside a worker: the caller is resolved
                                  first (pane tty, then MX_AGENT/MX_WORKER for
                                  a process with no controlling tty)

The read is one line, e.g.
  p2-inbox running (3m old), harness omp, health error (model `x` does not exist for the provider)
and it adds the health clause only when the harness is not healthy, so a wedged
worker (status still `running`) is distinguishable from a working one.

This sets a status and nothing else: it is a plain state write for a human,
the dashboard or the parent. It cannot reopen a finished worker; `mx worker send`
does. A worker finishes with `mx worker submit-result`
instead, which records the status and appends one structured line to its
outbox in one step; from inside a worker a self-write of `done` prints one
hint saying so and still exits 0.

The new status is affirmed only once the persisted record carries it: when
the call could only queue the report in the status channel, the output says
`queued` until the host merge lands.

`killed` is not a status you can write: it is the record of a closed tmux
session, so use `mx worker kill NAME`.

Inside a worker a one-word argument is the self-write shorthand, so a worker
literally named `done` cannot be read as `mx worker status done`: the read half
of this verb is a convenience, and `mx worker list --name NAME` (with or without
`--json`) is the same answer with a filter that has no arity ambiguity.
";

pub(crate) const WORKER_SUBMIT_HELP: &str = r#"mx worker submit-result — record a result and set the status

Usage:
  mx worker submit-result [--ok|--fail|--error] [--summary TEXT] [--files PATHS]
                          [--blocked TEXT] [--artifact PATH] [--stdin]
  mx worker submit-result NAME ...        report about another worker (orchestrator)

Appends one line to the worker's outbox
(<dir>/sandbox/<name>/OUTBOX.jsonl) and sets the status: `--ok` (the default)
sets `done`, `--fail` (or its alias `--error`) sets `error`. The parent reads
it with `mx worker inbox NAME`, whose cursor is per reader and at-least-once:
a crash between delivery and commit replays a line for the same reader
instead of losing it.

A finished worker cannot finish again with another outcome until `mx worker
send` or a restart reopens it. The result line is kept even then: the command
says that the status did not change, and exits 1. When the worker's folder was
moved or deleted there is no outbox to write: nothing is recorded, and the exit
code is 1.

A long write-up belongs in a file: pass its path with --artifact (repeatable) so the
line stays a short record your parent can read in one go.

Options:
  --ok, --fail, --error
                       whether the work succeeded (default: --ok); --error is
                       an alias of --fail. The boolean forms --ok=true|false
                       and --fail=true|false are accepted too (only true or
                       false, any case; --fail=false means the work succeeded)
  --summary TEXT       what you did, in one line
  --files PATHS        files you changed: comma-separated, repeatable, or
                       --files=PATHS — the same shape as --artifact
  --blocked TEXT       what stopped you, if anything
  --artifact PATH      pass the path of the long report here (repeatable), or
                       --artifact=PATH; the line stays one short record. The
                       path is trimmed, must not be empty or longer than 512
                       bytes, and is recorded as given (not checked to exist)
  --stdin              read --summary from standard input (multiline allowed)

The line is JSON: {"kind":"result","ok":true,"status":"done","summary":...,
"files":[...],"blocked":"","at":...,"project":...,"incarnation":...,
"artifact":[...]}, where at is the report time in epoch seconds, and project and
incarnation say which run of which worker it is about. The summary and the
blocked text keep their first 64 KiB each. A newline in either is folded to a
space, so --stdin collapses line breaks;
a newline inside an --artifact path is escaped, keeping the line single-line.

From inside a worker the name is optional: the resolved caller is used
(pane tty first; MX_AGENT/MX_WORKER only for a process with no controlling
tty whose claimed name matches a record).

This is the completion channel: it is always available, provided the caller
resolves to a record-backed worker, and it only writes that worker's own
record (the orchestrator may name a worker). A pane, or an env claim, with no record behind it is refused. A
worker that cannot report can never settle, so a wait on it would block
forever.

Exit code: 0 when the recorded result is --ok (the default), 1 when it is
--fail/--error, or when the record refused the status. The line is written first
either way, and the status is affirmed only once the persisted record
carries it (a channel-queued report is printed as "queued"). The exit
code reports the task outcome, so a caller branching on $? never reads a
failed task as a success.
"#;

pub(crate) const WORKER_WAIT_HELP: &str = r#"mx worker wait — wait until a worker finishes

Usage:
  mx worker wait [NAME...] [--objective|-O NAME] [--parent NAME]
                 [--pending] [--idle|--no-idle] [--json] [--timeout|-t SECS]

Waits for the named workers (all workers when none are named). A worker counts
as finished when its status is done, error, killed, paused, denied or exited. So
a harness that crashed ends the wait with exit code 0: read the statuses, not
only the exit code. The wait returns as soon as
one selected worker is finished: the report lists what finished and what is
still pending, so the caller can act on the result while the rest keep
running. With --idle, six seconds of unchanged terminal output also ends the
wait early, but an idle worker is still reported as pending, never as
finished: its status is still running. SECS is a whole number of seconds (no
suffixes), defaults to 45, and is clamped to 1..120.

Run the wait as a background job (a shell `&` or your harness's background
mode), not in the foreground: a foreground wait blocks the agent's loop until
a worker finishes or the timeout expires.

  --objective, -O NAME   wait for every worker of that objective, resolved on
                         each check, so a member spawned while you wait joins
                         the watch
  --parent NAME          wait for the direct children of that worker; an empty
                         string waits for the root workers
  --pending              ignore the workers that are already finished when the
                         wait starts, to wait for the rest of a scope; they are
                         listed under "already finished:", and when none is
                         left the wait returns 0 at once
  --idle / --no-idle     allow or forbid the six-second idle rule
  --json                 print {"report","timed_out","disappeared"} instead of
                         the prose report; the exit code is unchanged
  --timeout, -t SECS     give up after SECS seconds

Every explicit scope — named workers, --objective or --parent — starts with
--no-idle: a quiet worker is usually one that is thinking, and reporting it as
finished while it is still running invites a second wave over live workers.
Pass --idle to get the idle rule back. A scope that matches no worker at all
is an error, not a quiet success.

A worker whose pane is alive and silent for three minutes, and whose tail
names a cause that will not recover, is reported under errors: with its reason.
It is never counted as finished, because its harness is still running, and it
ends the wait only when no other selected worker is still working. The report
line is
"finished: ... . pending: ... . errors: ... . pending_approval: ... . statuses: ...".

A worker seen during the wait that is no longer there at the end — or
that came back under a different incarnation (a restart under the same
name) — is named under disappeared: ...: a vanished worker is reported,
never silently dropped from the verdict.

Exit code: 0 when the wait completed — a selected worker finished, every
selected worker finished, or it ended early under your own rule (--idle
settle, or a wedged pane under errors:). 1 when the timeout was reached with
work still unfinished (pending or pending_approval is not none), when a seen
worker disappeared, and 1 on an error such as an unknown name or an empty
scope.

When a worker is finished and its result is read, clean it up:
`mx worker kill NAME --forget` closes the session and deletes the record, and
`mx worker prune --done --yes` does it for a batch. Leaving finished
workers behind keeps their tmux sessions and records alive.
"#;

pub(crate) const WORKER_WATCH_HELP: &str = r#"mx worker watch — stream worker lifecycle events

Usage:
  mx worker watch [NAME...] [--all] [--json] [--since SEQ|TIMESTAMP]

Watches worker status transitions and prints one line per transition. Every
tick refreshes statuses from tmux too, so a harness that exits without calling
`mx worker submit-result` still produces a `worker.finished` event (from the
synthetic `exited` state). Events are appended to `events.jsonl` in the
project state directory (`mx config` prints that directory); the stream tails
that file, so events are not lost between watchers. The file rotates at 4 MiB to
`events.jsonl.1`; the numbers go on, and a replay that reaches further back than
those two files says so on stderr. A NAME without a worker is an error.

  --all                  watch every worker (the default when no NAME is given)
  --json                 print each event as one compact JSON object (NDJSON)
  --since SEQ|TIMESTAMP  replay events after sequence SEQ (or since a unix
                         timestamp in seconds) instead of starting at now

Each JSON event carries `seq`, `event` (`worker.spawned`, `worker.status` or
`worker.finished`), `name`, `status`, `prev_status`, `exit_code`, `report`,
`dir`, `harness`, `incarnation` and `ts`. `report` is the summary of the latest
`mx worker submit-result` line of this run of the worker, when one exists. A
`worker.status` event with a finished status is no new end: a message that did
not arrive had reopened the worker, which got its status back.

Without `--since` the watch starts at the current end of the log and prints
transitions observed from then on. With `--since` it first replays the log
after that cursor, then continues. Use `mx worker wait` when you want to stop
as soon as a worker finishes.

Finish hook:
  [notifications]
  on_worker_finish = "command"

When a worker reaches a finished status (done, error, exited, killed, denied or
paused), mx runs the configured command with `/bin/sh -c` and sets
MX_WORKER_NAME, MX_WORKER_STATUS, MX_WORKER_DIR and MX_WORKER_REPORT (plus
MX_WORKER_EXIT_CODE when known, MX_WORKER_EVENT, MX_WORKER_INCARNATION and
MX_PROJECT). The hook runs once each time a worker finishes, in the background,
without blocking the mx command that observed the transition. A worker that a
message or a restart set to work again finishes again, and so does one whose
report arrives after mx took it for exited or failed. A worker that seems to exit
and come back runs the hook once.

There is no background service. A worker that reports its result triggers the
hook itself; a harness that just exits is noticed by the next mx command that
reads the workers. Keep a watch, a wait or the dashboard running if the hook must
not be late.
"#;

pub(crate) const WORKER_RESTART_HELP: &str = r"mx worker restart — restart a worker in the same tmux session

Usage:
  mx worker restart NAME [--fresh] [--model NAME]

Restarts the worker's harness in the same tmux session. The worker resumes its
conversation when the harness can, and otherwise gets its task again; --fresh
starts a new conversation instead. Omitted options keep the recorded values.
`mx docs agents` says what each harness can resume. Refused for a worker that is
pending, denied, killed or still starting, and for the caller's own session. A
worker may only restart its own descendants.
`--model NAME` pins a new model (an empty value clears it) and needs a harness
with `model_args`.
";

pub(crate) const WORKER_KILL_HELP: &str = r"mx worker kill — close a worker's tmux session

Usage:
  mx worker kill NAME [--forget] [--force]

Closes the tmux session; the record stays listed until --forget deletes it.
Children of the worker are closed with it.

A worker may only close its own descendants: any other worker is refused, with
or without --force. Its own session is refused too: the kill would end that
session before it can report, and the parent would wait out its timeout with no
result. Finish with `mx worker submit-result` and let the parent close the
session. --force closes the caller's own session anyway.
";

pub(crate) const WORKER_PRUNE_HELP: &str = r"mx worker prune — bulk-remove finished workers

Usage:
  mx worker prune [--done] [--failed] [--forget] [--dry-run] [--yes] [--parent NAME]

Kills the tmux session and forgets the record of every selected worker in one
pass, like `mx worker kill NAME --forget`, but without its children: a
descendant that is not selected itself is left alone and named in the output.
The selection is by status:

  (no flag)   done workers only (the safe default)
  --done      done workers (explicit; unions with --failed)
  --failed    error workers (a run that failed)
  --dry-run   list what would be removed, remove nothing
  --yes       remove the selected workers; required unless --dry-run
  --parent    only the direct children of NAME (grandchildren are named as
              skipped)
  --forget    accepted for symmetry with kill; prune forgets by default

Without --yes and without --dry-run, prune refuses and removes nothing. Run by a
worker, it only considers that worker's descendants. A worker that cannot be
removed is named, the others still go, and the exit code is 1. An error that mx
only read on the screen is skipped while the session still runs: look at that
worker, or close it with `mx worker kill NAME --forget`.

Examples:
  mx worker prune --dry-run        # preview the done workers
  mx worker prune --yes            # remove every done worker
  mx worker prune --failed --yes   # clear only the failed ones
  mx worker prune --done --failed --yes  # clear the done and the failed ones
";

pub(crate) const WORKER_APPROVE_HELP: &str = r#"mx worker approve|deny — decide a worker spawned with --approve

Usage:
  mx worker approve NAME
  mx worker deny NAME [REASON]
  mx worker deny (--name NAME | -n NAME) [--reason TEXT]

A worker spawned with `mx worker spawn --approve` (or under
general.default_approve = true) is recorded as `pending`: it shows up in
`mx worker list`, its harness has not started, and its inbox is untouched.

This is a help, not a security barrier. mx cannot tell a human from an agent: a
worker can approve what it asked for itself, or spawn with `--no-approve`.

  approve   launches it, exactly as if the spawn had not asked. The parent
            and objective are the ones the request recorded, not the ones the
            approver's environment would imply.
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

/// The overview index, rendered once: `mx help` and `mx --help` both print it,
/// so the usage lines live in `cli::surface` and only this substitution is
/// here. [`HELP`] carries a marker where the lines go.
pub(crate) fn index() -> &'static str {
    static PAGE: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    PAGE.get_or_init(|| {
        HELP.replace(
            INDEX_MARKER,
            &crate::vocabulary::surface::index_lines().join("\n"),
        )
        .replace(ALIASES_MARKER, &alias_block())
    })
}

/// The alias paragraph: every accepted spelling, grouped by canonical verb.
/// One list, so changing a spelling edits one table row.
fn alias_block() -> String {
    use std::fmt::Write as _;
    let mut out = String::from(
        "Aliases work from the top level (`mx <word>`) and inside `mx worker <word>`:\n",
    );
    for verb in crate::vocabulary::surface::VERBS {
        if verb.aliases.is_empty() {
            continue;
        }
        let mut shown: Vec<String> = Vec::new();
        for alias in verb.aliases {
            let text = if alias.contains(' ') {
                format!("mx {alias}")
            } else if verb.path.starts_with("worker ") && !verb.top_level_aliases.contains(alias) {
                format!("mx worker {alias}")
            } else {
                format!("mx {alias}")
            };
            let text = format!("`{text}`");
            if !shown.contains(&text) {
                shown.push(text);
            }
        }
        let _ = writeln!(out, "  mx {:<22} {}", verb.path, shown.join(", "));
    }
    for group in crate::vocabulary::surface::GROUPS {
        if group.aliases.is_empty() {
            continue;
        }
        let shown: Vec<String> = group
            .aliases
            .iter()
            .map(|alias| format!("`mx {alias}`"))
            .collect();
        let _ = writeln!(out, "  mx {:<22} {}", group.path, shown.join(", "));
    }
    out.truncate(out.trim_end().len());
    out
}

/// Substitute the runtime markers a page carries. Pages are static text; the
/// index, alias and harness lists are the only parts built from other modules
/// ([`super::surface`] and [`harness_names`]), so a page with none is
/// returned untouched.
fn render(page: &'static str) -> &'static str {
    if page.contains(INDEX_MARKER) || page.contains(ALIASES_MARKER) {
        return index();
    }
    if page.contains(WORKER_INDEX_MARKER) {
        static PAGE: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        return PAGE.get_or_init(|| {
            page.replace(
                WORKER_INDEX_MARKER,
                &crate::vocabulary::surface::worker_index_lines().join("\n"),
            )
        });
    }
    if page.contains(HARNESSES_MARKER) || page.contains(HARNESSES_PIPED_MARKER) {
        return expand_page(page);
    }
    page
}

/// Expand a page's harness markers once, and keep the result for the life of
/// the process: a page is `&'static str`, so its rendered form must be too, and
/// a help answer may not touch the filesystem or allocate on every call.
fn expand_page(page: &'static str) -> &'static str {
    /// Each page that carries a marker appears once; two entries for the same
    /// text would be the same page.
    static RENDERED: std::sync::Mutex<Vec<(&'static str, &'static str)>> =
        std::sync::Mutex::new(Vec::new());
    let mut rendered = RENDERED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((_, text)) = rendered.iter().find(|(source, _)| *source == page) {
        return text;
    }
    let text: &'static str = Box::leak(expand_harnesses(page).into_owned().into_boxed_str());
    rendered.push((page, text));
    text
}

/// The page for a help path, or the refusal for a path mx does not know
/// (CLI-02: `mx help typo` and `mx worker typo --help` used to print a general
/// page at exit 0, which reads as success for a command that does not exist).
///
/// A trailing `--help`/`-h` asks for the page before it, so
/// `mx help worker spawn --help` is the same request as
/// `mx help worker spawn`.
pub(crate) fn page_for(path: &[String]) -> Result<&'static str, String> {
    let mut end = path.len();
    while end > 0 && matches!(path[end - 1].as_str(), "--help" | "-h") {
        end -= 1;
    }
    let path = &path[..end];
    let Some(first) = path.first().map(String::as_str) else {
        return Ok(index());
    };
    let rest = &path[1..];
    if let Some(group) = crate::vocabulary::surface::group_name(first) {
        return match rest {
            // A group word always has a page: `GROUPS` carries the const it
            // prints, so the `unwrap_or` fallback could never be taken.
            [] => Ok(render(
                crate::vocabulary::surface::group_page(group).expect("a group has a page"),
            )),
            // One lookup for both groups: a worker subcommand is the row
            // `worker <sub>`, which `verb` resolves through the table's own
            // aliases, so the worker branch this replaces restated it.
            [sub] => crate::vocabulary::surface::verb(&format!("{group} {sub}"))
                .map(|v| render(v.page))
                .ok_or_else(|| unknown_topic(path)),
            _ => Err(unknown_topic(path)),
        };
    }
    let Some(verb) = crate::vocabulary::surface::top_level_verb(first) else {
        return Err(unknown_topic(path));
    };
    // A top-level leaf command ignores an extra word (`mx help log anything`
    // keeps the log page, as it always did); a bare worker spelling does not.
    if rest.is_empty() || verb.path == first {
        return Ok(render(verb.page));
    }
    Err(unknown_topic(path))
}

/// The refusal for a help path mx does not know: the path, and a suggestion
/// from the same table — scoped to the group the caller was already
/// addressing, else across the top-level names.
fn unknown_topic(path: &[String]) -> String {
    let first = path.first().map_or("", String::as_str);
    let (token, prefix, candidates): (&str, String, Vec<&'static str>) =
        if let Some(group) = crate::vocabulary::surface::group_name(first) {
            path.get(1).map_or_else(
                || {
                    (
                        first,
                        "mx ".to_string(),
                        crate::vocabulary::surface::top_level_spellings(),
                    )
                },
                |sub| {
                    (
                        sub.as_str(),
                        format!("mx {group} "),
                        crate::vocabulary::surface::group_spellings(group),
                    )
                },
            )
        } else {
            (
                first,
                "mx ".to_string(),
                crate::vocabulary::surface::top_level_spellings(),
            )
        };
    let suggestion = crate::util::did_you_mean(token, &candidates)
        .map_or_else(String::new, |best| {
            format!("\n\n  did you mean `{prefix}{best}`?")
        });
    let full = path
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(" ");
    format!(
        "unknown help topic `{}`{suggestion}\n\n  run `mx help` for the command list",
        crate::util::display_safe(&full, false)
    )
}

/// `mx COMMAND --help`: the flag asks for the page of the command path before
/// it. A flag at position 0 is the bare overview (`mx --help`). The scan stops
/// where the command's free text begins (arity from `cli::surface`):
/// `mx worker list --json --help` is a query, `mx worker send NAME --help`
/// asks for the send page instead of typing the flag into a pane, and
/// `mx worker send NAME "fix --help"` is still a message.
pub(crate) fn flag_page(args: &[String]) -> Result<Option<&'static str>, String> {
    let Some(first) = args.first().map(String::as_str) else {
        return Ok(None);
    };
    if first == "--help" || first == "-h" {
        return Ok(Some(index()));
    }
    if let Some(group) = crate::vocabulary::surface::group_name(first) {
        if let Some(second) = args.get(1).map(String::as_str) {
            let full = format!("{group} {second}");
            if let Some(verb) = crate::vocabulary::surface::verb(&full) {
                return Ok(crate::vocabulary::surface::help_query(verb, &args[2..])
                    .map(|_| ())
                    .and_then(|()| page_for(&args[..2]).ok()));
            }
        }
        // An unknown second word keeps the CLI-02 refusal: a help flag right
        // after it is not a request for the group page.
        if let Some(pos) = args.iter().position(|a| a == "--help" || a == "-h") {
            if pos <= 2 {
                return page_for(&args[..pos]).map(Some);
            }
        }
        return Ok(None);
    }
    let Some(verb) = crate::vocabulary::surface::verb(first) else {
        return args
            .iter()
            .position(|a| a == "--help" || a == "-h")
            .filter(|pos| *pos <= 2)
            .map(|pos| page_for(&args[..pos]))
            .transpose();
    };
    Ok(crate::vocabulary::surface::help_query(verb, &args[1..])
        .and_then(|_| page_for(&args[..1]).ok()))
}

/// Every piece of text compiled into the binary, keyed by the name the guards
/// report it under: each page as it ships (markers expanded), the embedded
/// playbooks, the orchestrator notes and the harness brief.
///
/// One list, so a new page cannot be missing from the checks that walk all of
/// them: the command/flag guard in this module and the removed-tool guard in
/// `config::instructions`. `Box::leak` keeps the `&'static str` shape callers
/// assert on; the list is built at most once per test.
#[cfg(test)]
pub(crate) fn compiled_texts() -> Vec<(&'static str, &'static str)> {
    vec![
        ("HELP", index()),
        ("OBJECTIVE_HELP", OBJECTIVE_HELP),
        ("FEEDBACK_HELP", FEEDBACK_HELP),
        ("INIT_HELP", INIT_HELP),
        ("INSTALL_HELP", render(INSTALL_HELP)),
        ("DOCS_HELP", DOCS_HELP),
        ("DOCTOR_HELP", DOCTOR_HELP),
        ("LOG_HELP", LOG_HELP),
        ("CONFIG_HELP", CONFIG_HELP),
        ("MODELS_HELP", MODELS_HELP),
        ("RESTORE_HELP", RESTORE_HELP),
        ("DASHBOARD_HELP", DASHBOARD_HELP),
        ("BACK_HELP", BACK_HELP),
        ("ORCHESTRATOR_PROMPT_HELP", ORCHESTRATOR_PROMPT_HELP),
        ("ORCHESTRATOR_SKILL_HELP", ORCHESTRATOR_SKILL_HELP),
        ("WORKER_HELP", render(WORKER_HELP)),
        ("WORKER_SPAWN_HELP", render(WORKER_SPAWN_HELP)),
        ("WORKER_SPAWN_TEAM_HELP", WORKER_SPAWN_TEAM_HELP),
        ("WORKER_LIST_HELP", WORKER_LIST_HELP),
        ("WORKER_CHILDREN_HELP", WORKER_CHILDREN_HELP),
        ("WORKER_OPEN_HELP", WORKER_OPEN_HELP),
        ("WORKER_SEND_HELP", WORKER_SEND_HELP),
        ("WORKER_CAPTURE_HELP", WORKER_CAPTURE_HELP),
        ("WORKER_INBOX_HELP", WORKER_INBOX_HELP),
        ("WORKER_MESSAGES_HELP", WORKER_MESSAGES_HELP),
        ("WORKER_BROADCAST_HELP", WORKER_BROADCAST_HELP),
        ("WORKER_STATUS_HELP", WORKER_STATUS_HELP),
        ("WORKER_SUBMIT_HELP", WORKER_SUBMIT_HELP),
        ("WORKER_WAIT_HELP", WORKER_WAIT_HELP),
        ("WORKER_WATCH_HELP", WORKER_WATCH_HELP),
        ("WORKER_RESTART_HELP", WORKER_RESTART_HELP),
        ("WORKER_KILL_HELP", WORKER_KILL_HELP),
        ("WORKER_PRUNE_HELP", WORKER_PRUNE_HELP),
        ("WORKER_APPROVE_HELP", WORKER_APPROVE_HELP),
        ("SKILL.md", crate::skill::playbook()),
        ("supervision-checklist.md", crate::skill::checklist()),
        (
            "ORCHESTRATOR.md",
            Box::leak(crate::config::orchestrator_instructions().into_boxed_str()),
        ),
        (
            "capability_cli_lines",
            Box::leak(
                crate::config::instructions::capability_cli_lines()
                    .join("\n")
                    .into_boxed_str(),
            ),
        ),
        ("brief", Box::leak(brief_text().into_boxed_str())),
    ]
}

/// The harness brief as a worker receives it, with fixed placeholder values.
#[cfg(test)]
fn brief_text() -> String {
    let vars = crate::config::Vars {
        name: "worker",
        task: "task",
        dir: "/tmp/project",
        session: "mx-worker",
        orchestrator: "main",
        parent: "",
        root: "/tmp/project",
        brief: "",
        model: "",
        plan_args: &[],
        home: "/home/user",
        uid: "1000",
        runtime: "/run/user/1000",
        objective: "",
        objective_text: "",
    };
    crate::config::brief(&vars)
}

/// Explain the subcommands agents expect from the broader mx specification.
/// Answering "unknown subcommand" alone reads like a typo; naming the feature
/// as not-yet-implemented is what stops a source dive.
pub(crate) fn unimplemented_worker_hint(sub: &str) -> &'static str {
    match sub {
        "purge" | "rm-files" => "\n\n  not implemented; mx worker kill only closes the session",
        // Plausible inventions from the tool vocabulary: name the verb that
        // does the job instead of leaving the reader with a typo.
        "stop" => "\n\n  to close a worker use `mx worker kill NAME`",
        "logs" => "\n\n  to read a terminal use `mx worker capture NAME`",
        "result" => {
            "\n\n  a result is read with `mx worker inbox NAME` and written with `mx worker submit-result`"
        }
        "show" | "info" => "\n\n  use `mx worker status NAME` to read one worker",
        _ => "",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(words: &[&str]) -> Vec<String> {
        words.iter().map(|w| String::from(*w)).collect()
    }

    /// The index is the only discovery surface before config loads. A command
    /// that dispatch answers but the index omits is invisible to an agent, so
    /// pin every primary command here.
    #[test]
    fn the_index_names_every_command() {
        let text = index();
        for needle in [
            "mx init",
            "mx worker list",
            "mx tui",
            "mx dashboard",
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
            "mx objective",
            "mx feedback",
            "mx back",
            "mx doctor",
            "mx log",
            "mx config",
            "mx install",
            "mx restore",
            "mx orchestrator-prompt",
            "mx orchestrator-skill",
            "mx models",
        ] {
            assert!(text.contains(needle), "HELP index lost `{needle}`");
        }
        assert!(
            !text.contains("<!--MX_"),
            "an index marker leaked into the page"
        );
    }

    /// The harness list is registry data, not page text. Every page that names
    /// it must spell the list `builtin_names()` returns, in `BUILTINS` order,
    /// so a built-in added to the registry reaches the pages without a second
    /// edit — and a page that keeps its own copy fails here. Three such copies
    /// had already lost `freebuff`.
    #[test]
    fn the_harness_pages_read_the_registry() {
        let (names, piped) = harness_names();
        // `piped` is derived from `names`, so asserting the derivation back at
        // itself could never fail. Check what the pages need from each form.
        assert!(
            !piped.contains(", "),
            "the piped form kept a comma: {piped}"
        );
        assert_eq!(
            piped.matches('|').count(),
            names.matches(", ").count(),
            "one separator per name: {piped}"
        );
        for name in crate::harness::builtin_names().split(", ") {
            assert!(
                piped.split('|').any(|piped_name| piped_name == name),
                "`{name}` is missing from the piped form: {piped}"
            );
        }

        let install = page_for(&path(&["install"])).expect("the install page exists");
        // The install page names no harness list any more: there is nothing
        // harness-specific to install, so `[HARNESS]` only picks the file. It
        // must still name the one harness whose file differs, and the old
        // `mx install <every built-in>` form must be gone.
        assert!(
            install.contains("mx install [HARNESS]"),
            "the install usage is not the file-only form:\n{install}"
        );
        assert!(
            install.contains("mx install claude") && install.contains("CLAUDE.md"),
            "the install page does not name the one file that differs:\n{install}"
        );
        assert!(
            !install.contains(piped),
            "the install page still pastes the harness list:\n{install}"
        );

        let spawn = page_for(&path(&["worker", "spawn"])).expect("the spawn page exists");
        assert!(
            spawn.contains(&format!("Built-ins: {names}.")),
            "the spawn page lost a built-in:\n{spawn}"
        );

        // The overview prints the same usage line through `index_line`.
        assert!(
            index().contains("mx install [HARNESS]"),
            "the index lost the `mx install` usage"
        );
    }

    /// A page reaches the reader through [`render`]; one that skipped it would
    /// ship `<!--MX_HARNESSES-->` as if it were English.
    #[test]
    fn no_rendered_page_leaks_a_marker() {
        let mut pages = vec![index().to_string()];
        for verb in crate::vocabulary::surface::VERBS {
            pages.push(render(verb.page).to_string());
        }
        for group in crate::vocabulary::surface::GROUPS {
            pages.push(render(group.page).to_string());
        }
        pages.extend(crate::vocabulary::surface::index_lines());
        for page in pages {
            assert!(
                !page.contains("<!--MX_"),
                "a marker leaked into a page:\n{page}"
            );
        }
    }

    /// Every row in the command table reaches its page, through `mx help …`,
    /// `mx <verb> --help` and both accepted spellings. The table is the only
    /// place a command is registered, so a typo in one shows up here.
    #[test]
    fn every_table_entry_reaches_its_page() {
        for verb in crate::vocabulary::surface::VERBS {
            let words: Vec<&str> = verb.path.split(' ').collect();
            assert_eq!(
                page_for(&path(&words)),
                Ok(render(verb.page)),
                "`mx help {words:?}`"
            );
            let mut with_flag = words.clone();
            with_flag.push("--help");
            assert_eq!(
                flag_page(&path(&with_flag)),
                Ok(Some(render(verb.page))),
                "`mx {} --help`",
                verb.path,
            );
            for alias in verb.aliases {
                let alias_words: Vec<&str> = alias.split(' ').collect();
                // A worker-only spelling (`mx start`) is not a top-level help
                // path; only a documented top-level spelling is.
                if alias_words.len() == 1 && !verb.top_level_aliases.contains(alias) {
                    continue;
                }
                assert_eq!(
                    page_for(&path(&alias_words)),
                    Ok(render(verb.page)),
                    "`mx help {alias}`",
                );
            }
        }
        for group in crate::vocabulary::surface::GROUPS {
            assert_eq!(page_for(&path(&[group.path])), Ok(render(group.page)));
            assert_eq!(
                flag_page(&path(&[group.path, "--help"])),
                Ok(Some(render(group.page)))
            );
            for alias in group.aliases {
                assert_eq!(page_for(&path(&[alias])), Ok(render(group.page)));
            }
        }
    }

    /// CLI-02: a bare prefix keeps the overview, a known path keeps its page,
    /// and an unknown path is an error with a suggestion.
    #[test]
    fn unknown_help_paths_are_errors_with_suggestions() {
        for known in [
            &[][..],
            &["worker"][..],
            &["worker", "spawn"][..],
            &["objective", "list"][..],
            &["worker", "kill"][..],
            &["log"][..],
            &["log", "anything"][..],
            &["spawn"][..],
            &["help"][..],
            &["--help"][..],
        ] {
            assert!(
                page_for(&path(known)).is_ok(),
                "`{known:?}` must stay a help page"
            );
        }
        let err = page_for(&path(&["worker", "spwan"])).expect_err("a typo must be refused");
        assert!(err.contains("unknown help topic `worker spwan`"), "{err}");
        assert!(err.contains("did you mean `mx worker spawn`"), "{err}");
        let err = page_for(&path(&["typo"])).expect_err("an unknown topic must be refused");
        assert!(err.contains("unknown help topic `typo`"), "{err}");
        assert!(err.contains("mx help"), "{err}");
        // A group validates its second word; a leaf ignores it.
        assert!(page_for(&path(&["objective", "bogus"])).is_err());
        assert_eq!(page_for(&path(&["log", "anything"])), Ok(LOG_HELP));
        // `mx worker typo --help`: the flag right after the path.
        assert!(flag_page(&path(&["worker", "typo", "--help"])).is_err());
        // A `--help` in the free-text slot answers instead of being typed.
        assert_eq!(
            flag_page(&path(&["worker", "send", "name", "--help"])),
            Ok(Some(WORKER_SEND_HELP))
        );
        // A message after the name starts the payload.
        assert_eq!(
            flag_page(&path(&["worker", "send", "name", "fix", "--help"])),
            Ok(None)
        );
        assert_eq!(
            flag_page(&path(&["worker", "spawn", "--name", "x"])),
            Ok(None)
        );
        // Past the free-text argument there is nothing to answer with.
        assert_eq!(
            flag_page(&path(&["worker", "spawn", "do work", "--help"])),
            Ok(None)
        );
    }
    /// Editorial conventions of the index (see the module docs): the three
    /// canonical placeholders, and no `an worker`. Pinned so an index edit
    /// cannot drift back to a second spelling.
    #[test]
    fn the_index_keeps_the_help_conventions() {
        let text = index();
        assert!(!text.contains("an worker"), "`an worker` is not English");
        assert!(text.contains("--harness HARNESS"), "harness placeholder");
        assert!(text.contains("--model NAME"), "model placeholder");
        assert!(
            text.contains("[--approve-timeout SECS]"),
            "seconds placeholder"
        );
    }

    /// The `STATE` word list on the index and on the status page is a second
    /// copy of `registry::SETTABLE_STATUSES`, the only definition. Pin both to
    /// it: adding a settable state otherwise leaves the two texts advertising
    /// fewer states than the parser accepts, and nothing noticed.
    #[test]
    fn the_status_word_lists_match_the_registry() {
        let words = crate::registry::SETTABLE_STATUSES.join("|");
        assert!(
            index().contains(&words),
            "the index lost a settable state: {words}"
        );
        let page = page_for(&path(&["worker", "status"])).expect("the status page exists");
        assert!(
            page.contains(&words),
            "the status page lost a settable state: {words}"
        );
    }

    /// Every `mx <verb>` and `--flag` named in compiled text must resolve
    /// through the command table (`cli::surface`). This is the class of bug
    /// the audits found in three different places: the compiled playbook
    /// advertised `mx sandbox --help`, the brief advertised `status killed`,
    /// and a prompt named `list --parent`. One walk over the text that ships
    /// inside the binary catches the next one.
    #[test]
    fn compiled_text_only_names_commands_the_surface_has() {
        let texts = shipped_texts();
        let mut problems = Vec::new();
        for (name, text) in texts {
            problems.extend(text_problems(name, text));
        }
        assert!(
            problems.is_empty(),
            "compiled text advertises:\n{}",
            problems.join("\n")
        );
    }

    /// Names of the control surfaces mx used to ship and no longer does. A page
    /// or a doc that names one sends an agent to a call that cannot work, and a
    /// plain token scan is enough to keep them out: extend the list when a
    /// surface is removed, never when one is added.
    const REMOVED_SURFACES: &[&str] = &[
        "--mx-tools",
        "mx_tools",
        "messages: true",
        // The removed server's tool table, in full: a page that tells an agent
        // to call one of these sends it to an API that does not exist. The
        // real commands are `mx worker inbox NAME`, `mx worker children`,
        // `mx worker messages`, `mx worker send` and `mx worker submit-result`.
        "spawn_worker",
        "list_workers",
        "list_models",
        "read_worker",
        "message_worker",
        "message_parent",
        "message_children",
        "message_objective",
        "set_worker_status",
        "wait_workers",
        "report_feedback",
        // The mechanism that gated the table, gone with it.
        "CLI gate",
    ];

    /// Every shipped text, compiled or not: the pages the binary prints, the
    /// playbook baked in with `include_str!`, and the docs an agent reads in
    /// the tree. The command/flag walk below and the removed-surface scan share
    /// this one list, so a new page is covered by both the moment it is added.
    fn shipped_texts() -> Vec<(&'static str, &'static str)> {
        vec![
            ("HELP", index()),
            ("OBJECTIVE_HELP", OBJECTIVE_HELP),
            ("FEEDBACK_HELP", FEEDBACK_HELP),
            ("INIT_HELP", INIT_HELP),
            ("INSTALL_HELP", render(INSTALL_HELP)),
            ("DOCS_HELP", DOCS_HELP),
            ("DOCTOR_HELP", DOCTOR_HELP),
            ("LOG_HELP", LOG_HELP),
            ("CONFIG_HELP", CONFIG_HELP),
            ("MODELS_HELP", MODELS_HELP),
            ("RESTORE_HELP", RESTORE_HELP),
            ("DASHBOARD_HELP", DASHBOARD_HELP),
            ("BACK_HELP", BACK_HELP),
            ("ORCHESTRATOR_PROMPT_HELP", ORCHESTRATOR_PROMPT_HELP),
            ("ORCHESTRATOR_SKILL_HELP", ORCHESTRATOR_SKILL_HELP),
            ("WORKER_HELP", render(WORKER_HELP)),
            ("WORKER_SPAWN_HELP", render(WORKER_SPAWN_HELP)),
            ("WORKER_SPAWN_TEAM_HELP", WORKER_SPAWN_TEAM_HELP),
            ("WORKER_LIST_HELP", WORKER_LIST_HELP),
            ("WORKER_CHILDREN_HELP", WORKER_CHILDREN_HELP),
            ("WORKER_OPEN_HELP", WORKER_OPEN_HELP),
            ("WORKER_SEND_HELP", WORKER_SEND_HELP),
            ("WORKER_CAPTURE_HELP", WORKER_CAPTURE_HELP),
            ("WORKER_INBOX_HELP", WORKER_INBOX_HELP),
            ("WORKER_MESSAGES_HELP", WORKER_MESSAGES_HELP),
            ("WORKER_BROADCAST_HELP", WORKER_BROADCAST_HELP),
            ("WORKER_STATUS_HELP", WORKER_STATUS_HELP),
            ("WORKER_SUBMIT_HELP", WORKER_SUBMIT_HELP),
            ("WORKER_WAIT_HELP", WORKER_WAIT_HELP),
            ("WORKER_WATCH_HELP", WORKER_WATCH_HELP),
            ("WORKER_RESTART_HELP", WORKER_RESTART_HELP),
            ("WORKER_KILL_HELP", WORKER_KILL_HELP),
            ("WORKER_PRUNE_HELP", WORKER_PRUNE_HELP),
            ("WORKER_APPROVE_HELP", WORKER_APPROVE_HELP),
            ("SKILL.md", crate::skill::playbook()),
            ("supervision-checklist.md", crate::skill::checklist()),
            (
                "ORCHESTRATOR.md",
                Box::leak(crate::config::orchestrator_instructions().into_boxed_str()),
            ),
            (
                "capability_cli_lines",
                Box::leak(
                    crate::config::instructions::capability_cli_lines()
                        .join("\n")
                        .into_boxed_str(),
                ),
            ),
            ("brief", Box::leak(brief_text().into_boxed_str())),
        ]
    }

    /// The docs an agent reads in the tree. They are not compiled into the
    /// binary, so the command walk above cannot check them line by line, but
    /// they are user-facing text and are scanned for removed surfaces.
    fn doc_texts() -> Vec<(&'static str, &'static str)> {
        vec![
            (
                "docs/agent-tools.md",
                include_str!("../../docs/agent-tools.md"),
            ),
            (
                "docs/architecture.md",
                include_str!("../../docs/architecture.md"),
            ),
            (
                "docs/dev-workflow.md",
                include_str!("../../docs/dev-workflow.md"),
            ),
            (
                "docs/sharp-edges.md",
                include_str!("../../docs/sharp-edges.md"),
            ),
            ("AGENTS.md", include_str!("../../AGENTS.md")),
        ]
    }

    /// The inverse guard: a shipped text must not name a control surface mx
    /// removed. `compiled_text_only_names_commands_the_surface_has` only checks
    /// tokens that follow `mx `, so a bare tool name — the spelling the removed
    /// server used, no `mx` prefix — passed every sweep until this test.
    #[test]
    fn no_shipped_text_names_a_removed_control_surface() {
        let mut problems = Vec::new();
        for (name, text) in shipped_texts().into_iter().chain(doc_texts()) {
            problems.extend(removed_surface_problems(name, text));
        }
        assert!(
            problems.is_empty(),
            "shipped text names a removed control surface:\n{}",
            problems.join("\n")
        );
    }

    /// One text's mentions of a removed surface, one problem per hit.
    fn removed_surface_problems(name: &str, text: &str) -> Vec<String> {
        let mut problems = Vec::new();
        for (line_no, line) in text.lines().enumerate() {
            for removed in REMOVED_SURFACES {
                if line.contains(removed) {
                    problems.push(format!(
                        "{name}:{}: `{removed}` was removed from mx",
                        line_no + 1
                    ));
                }
            }
        }
        problems
    }

    /// The scan above is only as good as its list, so prove every entry bites:
    /// each banned name planted in a page line must be reported, and the same
    /// line with the name swapped for the CLI command that replaced it must
    /// pass. Without this, a typo in the list (`message_child`, say) keeps the
    /// guard green while the wording it was meant to catch ships.
    #[test]
    fn the_removed_surface_guard_catches_every_banned_name() {
        assert!(!REMOVED_SURFACES.is_empty(), "the ban list emptied out");
        for removed in REMOVED_SURFACES {
            let text = format!("A worker's parent reads the result with the {removed} surface.\n");
            let problems = removed_surface_problems("probe", &text);
            assert!(
                problems.iter().any(|p| p.contains(removed)),
                "the guard let `{removed}` through: {problems:?}"
            );
        }
        let clean = "A worker's parent reads the result with `mx worker inbox NAME`.\n";
        assert!(
            removed_surface_problems("probe", clean).is_empty(),
            "the guard rejects the real command"
        );
    }

    /// One text's problems: an `mx <verb>` that resolves to nothing, a
    /// `--flag` no command declares, and — on a line that *is* a command
    /// (an index or usage line) — a flag that line's own verb does not parse.
    /// The last check is what pins `mx worker list --parent`: `--parent` is a
    /// real flag of `wait` and `prune`, so a global flag set alone would pass
    /// it.
    fn text_problems(name: &str, text: &str) -> Vec<String> {
        let declared = declared_flags();
        let mut problems = Vec::new();
        for (line_no, line) in text.lines().enumerate() {
            let mentioned = command_mentions(line);
            // The verb a command line is for, when the line opens with one.
            let leading = line.trim_start();
            let indent = line.len() - leading.len();
            let command_verb = if indent <= 6 && leading.starts_with("mx ") {
                mentioned
                    .first()
                    .and_then(|(words, _)| resolve_mention(words))
            } else {
                None
            };
            for (words, authoritative) in mentioned {
                if !authoritative {
                    continue;
                }
                if !mention_known(&words) {
                    problems.push(format!(
                        "{name}:{}: `mx {}` names no verb",
                        line_no + 1,
                        words.join(" ")
                    ));
                }
            }
            // The per-verb check reads the line's synopsis only: the prose
            // after it may name another verb's flag ("a worker spawned with
            // --approve" under `mx worker approve`).
            let synopsis = leading
                .split("  ")
                .next()
                .unwrap_or(leading)
                .split(" — ")
                .next()
                .unwrap_or(leading);
            for flag in flag_mentions(synopsis) {
                if !declared.contains(&flag.as_str()) {
                    problems.push(format!(
                        "{name}:{}: `{flag}` is no verb's flag",
                        line_no + 1
                    ));
                } else if let Some(verb) = command_verb {
                    let own = verb.flags.iter().any(|(name, _)| *name == flag);
                    if !own && !GLOBAL_FLAGS.contains(&flag.as_str()) {
                        problems.push(format!(
                            "{name}:{}: `{flag}` is not a flag of `mx {}`",
                            line_no + 1,
                            verb.path
                        ));
                    }
                }
            }
        }
        problems
    }

    /// Whether a mention names a known command: a group word alone is a page
    /// (`mx worker`), and a group plus a subcommand resolves through the
    /// table.
    fn mention_known(words: &[String]) -> bool {
        let Some(first) = words.first() else {
            return false;
        };
        if crate::vocabulary::surface::group_name(first).is_some() {
            return match words.get(1) {
                None => true,
                Some(second) if second.starts_with('-') => true,
                Some(second) => {
                    let sub = second.split('|').next().unwrap_or(second);
                    let group = crate::vocabulary::surface::group_name(first).expect("checked");
                    crate::vocabulary::surface::verb(&format!("{group} {sub}")).is_some()
                }
            };
        }
        crate::vocabulary::surface::top_level_verb(first).is_some()
    }

    /// The verb a mention names, group word included.
    fn resolve_mention(words: &[String]) -> Option<&'static crate::vocabulary::surface::Verb> {
        let first = words.first()?.as_str();
        if let Some(group) = crate::vocabulary::surface::group_name(first) {
            let second = words.get(1)?.as_str();
            if second.starts_with('-') {
                return None;
            }
            let sub = second.split('|').next().unwrap_or(second);
            return crate::vocabulary::surface::verb(&format!("{group} {sub}"));
        }
        crate::vocabulary::surface::top_level_verb(first)
    }

    /// The words after an `mx ` on a line, up to two, cleaned of Markdown and
    /// punctuation. A mention of the external `mx-<verb>` form or of `mx state`
    /// is not a command.
    fn command_mentions(line: &str) -> Vec<(Vec<String>, bool)> {
        let mut out = Vec::new();
        let mut from = 0;
        while let Some(pos) = line[from..].find("mx ") {
            let start = from + pos;
            from = start + 3;
            if start > 0 {
                let prev = line[..start].chars().next_back().unwrap_or(' ');
                if prev.is_alphanumeric() || prev == '-' || prev == '_' {
                    continue;
                }
            }
            let opened_in_backtick = line[..start].trim_end().ends_with('`');
            let mut words = Vec::new();
            for raw in line[from..].split_whitespace().take(2) {
                let word = raw.trim_matches(|c: char| {
                    !c.is_alphanumeric() && c != '-' && c != '<' && c != '>'
                });
                if word.is_empty() || word.starts_with('<') || word == "|" {
                    break;
                }
                if words.is_empty() && word.starts_with('-') {
                    break;
                }
                // A second token that opens a new span ("`mx workers`" after
                // "mx worker", "(an extra ..." after "mx workers") is prose.
                if !words.is_empty()
                    && (raw.starts_with('`') || raw.starts_with('(') || raw.starts_with('['))
                {
                    break;
                }
                // `mx state:` is prose, not a verb.
                if raw.ends_with(':') && word == "state" {
                    break;
                }
                words.push(word.to_string());
                // The mention ends at the closing backtick: what follows
                // ("`mx worker` is `mx worker list`") is prose.
                if opened_in_backtick && raw.ends_with('`') {
                    break;
                }
                if raw.ends_with('.') || raw.ends_with(',') || raw.ends_with(':') {
                    break;
                }
            }
            // The documented extension point: an unknown verb runs `mx-<verb>`.
            if words.first().is_some_and(|w| w == "foo") {
                continue;
            }
            if words.is_empty() {
                continue;
            }
            // A command *position* is the start of the line or a backticked
            // span. Prose uses "mx" too ("every mx call", "install mx into
            // ..."), and a description is not a command offer.
            let before = &line[..start];
            let trimmed = before.trim_end();
            let indent = before.len() - before.trim_start().len();
            // A command position is a line opening (at the index's own margin,
            // not a wrapped prose continuation) or a backticked span.
            let authoritative = (before.trim().is_empty() && indent <= 6)
                || trimmed.ends_with('`')
                || trimmed.ends_with("`(");
            out.push((words, authoritative));
        }
        out
    }

    /// Every `--flag` a line names, split out of the forms the pages use
    /// (`--a|--b`, `--a/--b`, `--a=VALUE`, `[--a N]`).
    fn flag_mentions(line: &str) -> Vec<String> {
        let mut out = Vec::new();
        for raw in line.split_whitespace() {
            let token = raw.trim_matches(|c: char| {
                !c.is_alphanumeric() && c != '-' && c != '=' && c != '|' && c != '/'
            });
            for part in token.split(['|', '/']) {
                let name = part.split('=').next().unwrap_or(part);
                if name.starts_with("--") && name.chars().nth(2).is_some_and(char::is_alphanumeric)
                {
                    out.push(name.to_string());
                }
            }
        }
        out
    }

    /// The flags every verb, the global options and `--help` accept.
    const GLOBAL_FLAGS: &[&str] = &[
        "--root",
        "-C",
        "--socket",
        "--version",
        "-V",
        "--help",
        "-h",
    ];

    fn declared_flags() -> Vec<&'static str> {
        let mut flags = GLOBAL_FLAGS.to_vec();
        for verb in crate::vocabulary::surface::VERBS {
            for (name, _) in verb.flags {
                flags.push(name);
            }
        }
        flags
    }

    /// Every option the parser accepts has to appear on the page that
    /// documents its verb. `cli::surface` is the single list of accepted
    /// spellings, and the pages are what an agent reads: an option the parser
    /// takes but no page names is invisible, which is how `-O`, `-D`, `-n` and
    /// `-t` went missing on six pages at once.
    #[test]
    fn every_parsed_flag_is_on_its_page() {
        let mut missing = Vec::new();
        for verb in crate::vocabulary::surface::VERBS {
            let words: Vec<String> = verb.path.split(' ').map(String::from).collect();
            let page = page_for(&words).expect("every verb in the table has a page");
            for (flag, _) in verb.flags {
                if !names_flag_token(page, flag) {
                    missing.push(format!("{}: {flag}", verb.path));
                }
            }
        }
        assert!(
            missing.is_empty(),
            "pages do not document these parsed flags:\n{}",
            missing.join("\n")
        );
    }

    /// `flag` appears on `text` as a whole token: nothing alphanumeric or `-`
    /// touching either end, so `--lines` is not satisfied by `--lines-x` and
    /// `-n` is not satisfied by `--no-idle`.
    fn names_flag_token(text: &str, flag: &str) -> bool {
        fn boundary(c: char) -> bool {
            !c.is_alphanumeric() && c != '-'
        }
        let mut from = 0;
        while let Some(pos) = text[from..].find(flag) {
            let start = from + pos;
            let end = start + flag.len();
            let before = text[..start].chars().next_back().is_none_or(boundary);
            let after = text[end..].chars().next().is_none_or(boundary);
            if before && after {
                return true;
            }
            from = start + 1;
        }
        false
    }

    /// The token matcher the page guard rests on: a short form is not satisfied
    /// by a longer option that merely starts with it.
    #[test]
    fn the_flag_token_matcher_needs_a_whole_token() {
        assert!(!names_flag_token("  --lines-x N", "--lines"));
        assert!(!names_flag_token("  [--no-idle]", "-n"));
        assert!(names_flag_token("  --lines, -n N", "--lines"));
        assert!(names_flag_token("  --lines, -n N", "-n"));
        assert!(names_flag_token("  [--objective|-O NAME]", "-O"));
    }

    /// The checker itself: a real command line with another verb's flag is
    /// refused, a correct one passes, and a `--help` is always allowed.
    #[test]
    fn the_text_checker_pins_a_flag_from_another_verb() {
        let problems = text_problems("t", "  mx worker list --parent");
        assert!(
            !problems.is_empty(),
            "another verb's flag passed the checker"
        );
        assert!(
            problems.iter().any(|p| p.contains("--parent")),
            "the checker complained about something else: {problems:?}"
        );
        assert!(text_problems("t", "  mx worker list --json").is_empty());
        assert!(text_problems("t", "  mx worker prune --parent NAME").is_empty());
        assert!(text_problems("t", "  mx worker list --json --help").is_empty());
    }
}
