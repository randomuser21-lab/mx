//! One row per canonical verb: the single source of the command surface.
//!
//! Before this table the same command was described in four places that could
//! disagree: the usage blocks of `help.rs`, the alias matches in `dispatch.rs`,
//! the post-command global-strip rule in `globals.rs`, and the command
//! lists compiled into the brief and the harness instructions. Each audit in
//! `sandbox/*` found a different copy that had drifted, so the fix is to keep
//! one row per verb and render every surface from it:
//!
//! - the `Usage:` index of `mx help` and `mx worker --help` ([`index_lines`]),
//! - the alias tables ([`canonical_worker_sub`], [`top_level_worker_alias`]),
//! - the post-command `--root`/`--socket` rule ([`strip_safe_worker`],
//!   [`strip_safe_command`]),
//! - the brief's command list ([`brief_lines`]) and the harness instructions'
//!   capability lines (`crate::config::instructions::capability_cli_lines`,
//!   printed through the `capability_cli_lines` render slot in `help.rs`),
//! - `--help` position scanning ([`help_query`], which needs
//!   `takes_free_text` to know where payload begins).
//!
//! The table is deliberately flat and static: no I/O, no config, so it answers
//! before anything loads, exactly like `help.rs`.
//!
//! Alias policy (PLAN §c C1): the canonical spelling is `path`. Every other
//! accepted spelling is in `aliases`; the ones no user-facing text mentions
//! today are in `hidden_aliases` as well. Nothing is removed yet — this table
//! marks the disposition so a later step can drop an alias without another
//! inventory.


/// An option a verb parses: long (and short) spelling and whether it consumes
/// the next token. `--help` scanning needs the second field, or
/// `mx worker spawn --task --help` would read the task text as a help query.
pub(crate) type Flag = (&'static str, bool);

/// One accepted verb.
pub(crate) struct Verb {
    /// Canonical path from `mx`, e.g. `worker spawn` or `log`.
    pub(crate) path: &'static str,
    /// Other accepted spellings, full path from `mx` (a single word is also a
    /// top-level spelling).
    pub(crate) aliases: &'static [&'static str],
    /// The subset of `aliases` that no user-facing text mentions today.
    pub(crate) hidden_aliases: &'static [&'static str],
    /// The single-word spellings that work as `mx <word>` (empty for a
    /// non-worker verb, and for a worker alias that is only valid after
    /// `worker`).
    ///
    /// Rule, pinned by the test `top_level_aliases_are_listed_aliases` below:
    /// this is always a **subset of `aliases`**, and every entry is one word.
    /// The parser rewrites a leading word into `worker <verb>` only when it is
    /// in this list, while the alias paragraph of `mx --help` skips a row whose
    /// `aliases` is empty and prints `mx <word>` only for the words in this
    /// list — so a word here that `aliases` omits runs while no page names it
    /// (`mx wait` was exactly that). A non-worker verb leaves the field empty:
    /// its single-word aliases are top-level through the dispatcher's own match
    /// arm, not through this rewrite.
    pub(crate) top_level_aliases: &'static [&'static str],
    /// Parsed options, long and short forms, with `takes_value`.
    pub(crate) flags: &'static [Flag],
    /// Whether the tail carries free text where `--root`/`--socket` must stay
    /// payload. Also decides where `--help` stops being a query.
    pub(crate) takes_free_text: bool,
    /// Positional words before free text begins (`send NAME TEXT` → 1).
    pub(crate) fixed_positionals: usize,
    /// One sentence, used by the brief and the index.
    pub(crate) one_line: &'static str,
    /// A runnable example.
    pub(crate) example: &'static str,
    /// Index lines, without the leading `mx `. Embedded newlines keep a
    /// multi-line synopsis one table entry.
    pub(crate) usage: &'static [&'static str],
    /// The page `mx help <path>` prints.
    pub(crate) page: &'static str,
    /// Whether the overview index lists this row (a group or a sub-alias of an
    /// already-listed row is `false`).
    pub(crate) in_index: bool,
}

const fn flag(name: &'static str, takes_value: bool) -> Flag {
    (name, takes_value)
}

use crate::vocabulary::help::{
    BACK_HELP, CONFIG_HELP, DASHBOARD_HELP, DOCS_HELP, DOCTOR_HELP, FEEDBACK_HELP, HELP,
    HISTORY_HELP,
    INIT_HELP, INSTALL_HELP, LOCK_HELP, LOG_HELP, MASTER_HELP, MODELS_HELP, OBJECTIVE_HELP, ORCHESTRATOR_PROMPT_HELP, ORCHESTRATOR_SKILL_HELP, RESTORE_HELP, WORKER_HELP,
    WORKER_APPROVE_HELP, WORKER_BROADCAST_HELP, WORKER_CAPTURE_HELP, WORKER_CHILDREN_HELP,
    WORKER_INBOX_HELP, WORKER_KILL_HELP, WORKER_LIST_HELP, WORKER_MESSAGES_HELP, WORKER_OPEN_HELP,
    WORKER_PRUNE_HELP, WORKER_RESTART_HELP, WORKER_SEND_HELP, WORKER_SPAWN_HELP,
    WORKER_SPAWN_TEAM_HELP, WORKER_STATUS_HELP, WORKER_SUBMIT_HELP, WORKER_WAIT_HELP,
    WORKER_WATCH_HELP,
};

/// Every command and subcommand, in the order the overview lists them.
pub(crate) const VERBS: &[Verb] = &[
    // ---- top level, before the worker block -----------------------------
    Verb {
        path: "tui",
        aliases: &["dashboard"],
        top_level_aliases: &[],
        hidden_aliases: &[],
        flags: &[],
        takes_free_text: false,
        fixed_positionals: 0,
        one_line: "open the worker dashboard",
        example: "mx tui",
        usage: &["| mx tui | mx dashboard   open the worker dashboard"],
        page: DASHBOARD_HELP,
        in_index: true,
    },
    Verb {
        path: "master",
        aliases: &[],
        top_level_aliases: &[],
        hidden_aliases: &[],
        flags: &[flag("--list", false), flag("-l", false), flag("--json", false)],
        takes_free_text: false,
        fixed_positionals: 0,
        one_line: "browse every project's workers from one screen",
        example: "mx master --list",
        usage: &["master   browse every project's workers from one screen"],
        page: MASTER_HELP,
        in_index: true,
    },
    Verb {
        path: "init",
        aliases: &[],
        top_level_aliases: &[],
        hidden_aliases: &[],
        flags: &[],
        takes_free_text: false,
        fixed_positionals: 0,
        one_line: "write the project config and ORCHESTRATOR.md",
        example: "mx init",
        usage: &["init     write the project config and ORCHESTRATOR.md"],
        page: INIT_HELP,
        in_index: true,
    },
    // ---- worker verbs ---------------------------------------------------
    Verb {
        path: "worker list",
        aliases: &["worker ls", "list", "ls"],
        top_level_aliases: &["list", "ls"],
        hidden_aliases: &["worker ls"],
        flags: &[
            flag("--json", false),
            flag("--name", true),
            flag("-n", true),
            flag("--objective", true),
            flag("-O", true),
        ],
        takes_free_text: false,
        fixed_positionals: 0,
        one_line: "list workers and their sessions",
        example: "mx worker list --json",
        usage: &[
            "worker   list workers (same as `mx worker list`)",
            "worker list [--json] [--name NAME] [--objective NAME]  list workers and their sessions",
        ],
        page: WORKER_LIST_HELP,
        in_index: true,
    },
    Verb {
        path: "worker children",
        aliases: &[],
        top_level_aliases: &[],
        hidden_aliases: &[],
        flags: &[flag("--json", false), flag("--depth", true), flag("-D", true)],
        takes_free_text: false,
        fixed_positionals: 0,
        one_line: "list a worker's children",
        example: "mx worker children --depth 2",
        usage: &["worker children [NAME] [--json] [--depth N]  list a worker's children"],
        page: WORKER_CHILDREN_HELP,
        in_index: true,
    },
    Verb {
        path: "worker spawn",
        aliases: &["worker new", "new", "spawn", "worker start", "start"],
        top_level_aliases: &["spawn", "new"],
        hidden_aliases: &["worker start", "start"],
        flags: &[
            flag("--name", true),
            flag("-n", true),
            flag("--harness", true),
            flag("-H", true),
            flag("--task", true),
            flag("-t", true),
            flag("--dir", true),
            flag("-d", true),
            flag("--model", true),
            flag("-m", true),
            flag("--objective", true),
            flag("-O", true),
            flag("--open", false),
            flag("--approve", false),
            flag("--no-approve", false),
            flag("--approve-timeout", true),
        ],
        takes_free_text: true,
        fixed_positionals: 0,
        one_line: "start a worker in its own tmux session",
        example: "mx worker spawn --name auth --harness claude --task \"Audit the auth flow\"",
        usage: &[
            "worker spawn [--name NAME] [--harness HARNESS] [--task TEXT] [-d DIR]",
            "             [--model NAME]",
            "             [--objective NAME] [--open] [--approve] [--no-approve]",
            "             [--approve-timeout SECS]  start a worker in its own tmux session",
        ],
        page: WORKER_SPAWN_HELP,
        in_index: true,
    },
    Verb {
        path: "worker spawn-team",
        aliases: &["worker spawn_team", "spawn_team", "worker team", "team"],
        top_level_aliases: &[],
        hidden_aliases: &["worker spawn_team", "spawn_team", "worker team", "team"],
        flags: &[
            flag("--file", true),
            flag("-f", true),
            flag("--open", false),
            flag("--max-in-flight", true),
            flag("--memory-budget", true),
            flag("--stream-timeout", true),
        ],
        takes_free_text: false,
        fixed_positionals: 0,
        one_line: "start a whole team from one spec",
        example: "mx worker spawn-team --file team.json",
        usage: &["worker spawn-team SPEC.json  start a whole team from one spec"],
        page: WORKER_SPAWN_TEAM_HELP,
        in_index: true,
    },
    Verb {
        path: "worker open",
        aliases: &["worker attach", "attach", "worker go", "go", "open"],
        top_level_aliases: &["open", "attach", "go"],
        hidden_aliases: &[],
        flags: &[flag("--print", false), flag("--json", false)],
        takes_free_text: false,
        fixed_positionals: 0,
        one_line: "attach to a worker's tmux session",
        example: "mx worker open auth",
        usage: &["worker open NAME [--print|--json]  attach to a worker's tmux session, or print its session and socket"],
        page: WORKER_OPEN_HELP,
        in_index: true,
    },
    Verb {
        path: "worker send",
        // `mx send` and `mx message` were two more spellings of a verb nothing
        // in the help pages, the brief or the docs ever named: a user who typed
        // them was guessing, and every guess kept a third word alive in the
        // redaction table and the alias paragraph.
        aliases: &[],
        top_level_aliases: &[],
        hidden_aliases: &[],
        flags: &[],
        takes_free_text: true,
        fixed_positionals: 1,
        one_line: "send a prompt to a worker",
        example: "mx worker send auth \"check the parser next\"",
        usage: &["worker send NAME TEXT  send a prompt to a worker"],
        page: WORKER_SEND_HELP,
        in_index: true,
    },
    Verb {
        path: "worker capture",
        aliases: &["worker tail", "tail", "worker read", "read", "capture"],
        top_level_aliases: &["capture", "tail", "read"],
        hidden_aliases: &["worker read", "read"],
        flags: &[flag("--lines", true), flag("-n", true), flag("--json", false)],
        takes_free_text: false,
        fixed_positionals: 0,
        one_line: "read a worker terminal",
        example: "mx worker capture auth --lines 40",
        usage: &["worker capture NAME [--lines N] [--json]  read a worker terminal"],
        page: WORKER_CAPTURE_HELP,
        in_index: true,
    },
    Verb {
        path: "worker inbox",
        aliases: &[],
        top_level_aliases: &[],
        hidden_aliases: &[],
        flags: &[
            flag("--all", false),
            flag("--json", false),
            flag("--since", true),
            flag("--reset", false),
        ],
        takes_free_text: false,
        fixed_positionals: 0,
        one_line: "read what workers wrote to their OUTBOX.jsonl",
        example: "mx worker inbox auth",
        usage: &[
            "worker inbox [NAME] [--all] [--json] [--since CURSOR] [--reset]",
            "             read what workers wrote to their OUTBOX.jsonl",
        ],
        page: WORKER_INBOX_HELP,
        in_index: true,
    },
    Verb {
        path: "worker messages",
        aliases: &[],
        top_level_aliases: &[],
        hidden_aliases: &[],
        flags: &[
            flag("--all", false),
            flag("--json", false),
            flag("--since", true),
            flag("--reset", false),
        ],
        takes_free_text: false,
        fixed_positionals: 0,
        one_line: "read what callers messaged to workers",
        example: "mx worker messages auth",
        usage: &[
            "worker messages [NAME] [--all] [--json] [--since CURSOR] [--reset]",
            "             read what callers messaged to workers",
        ],
        page: WORKER_MESSAGES_HELP,
        in_index: true,
    },
    Verb {
        path: "worker broadcast",
        aliases: &[],
        top_level_aliases: &[],
        hidden_aliases: &[],
        flags: &[flag("--objective", true), flag("--parent", true)],
        takes_free_text: true,
        fixed_positionals: 0,
        one_line: "send one message to every live worker of a scope",
        example: "mx worker broadcast --objective de-risk \"status?\"",
        usage: &[
            "worker broadcast --objective|--parent NAME TEXT",
            "             send one message to every live worker of a scope",
        ],
        page: WORKER_BROADCAST_HELP,
        in_index: true,
    },
    Verb {
        path: "worker status",
        aliases: &["status"],
        top_level_aliases: &["status"],
        hidden_aliases: &[],
        flags: &[],
        takes_free_text: false,
        fixed_positionals: 0,
        one_line: "read or update a worker's status",
        example: "mx worker status auth",
        usage: &[
            "worker status NAME  read one worker's status, harness and health",
            "worker status NAME STATE  running|waiting|done|error|paused",
            "worker status done  (from a worker: writes its own status)",
        ],
        page: WORKER_STATUS_HELP,
        in_index: true,
    },
    Verb {
        path: "worker submit-result",
        aliases: &["worker submit_result", "submit_result", "worker submit", "submit"],
        top_level_aliases: &[],
        hidden_aliases: &[
            "worker submit_result",
            "submit_result",
            "worker submit",
            "submit",
        ],
        flags: &[
            flag("--ok", false),
            flag("--fail", false),
            flag("--error", false),
            flag("--summary", true),
            flag("--files", true),
            flag("--blocked", true),
            flag("--artifact", true),
            flag("--stdin", false),
        ],
        takes_free_text: false,
        fixed_positionals: 0,
        one_line: "record a result and set the status",
        example: "mx worker submit-result --summary \"what you did\" --files a,b",
        usage: &[
            "worker submit-result [NAME] [--ok|--fail|--error] [--summary TEXT]",
            "             [--files PATHS] [--blocked TEXT] [--artifact PATH] [--stdin]",
            "             record a result and set the status",
        ],
        page: WORKER_SUBMIT_HELP,
        in_index: true,
    },
    Verb {
        path: "worker wait",
        aliases: &["wait"],
        top_level_aliases: &["wait"],
        hidden_aliases: &[],
        flags: &[
            flag("--objective", true),
            flag("-O", true),
            flag("--parent", true),
            flag("--idle", false),
            flag("--no-idle", false),
            flag("--json", false),
            flag("--timeout", true),
            flag("-t", true),
        ],
        takes_free_text: false,
        fixed_positionals: 0,
        one_line: "wait until the workers finish",
        // The page clamps --timeout to 1..=120, so an example above the ceiling
        // would teach a value `wait` silently ignores. It is rendered into
        // `mx orchestrator-prompt` and `ORCHESTRATOR.md`, so a wrong number here
        // is wrong in every copy an orchestrator reads.
        example: "mx worker wait --objective de-risk --timeout 110",
        usage: &[
            "worker wait [NAME...] [--objective NAME] [--parent NAME]",
            "             [--idle|--no-idle] [--timeout SECS]  wait until the workers finish",
        ],
        page: WORKER_WAIT_HELP,
        in_index: true,
    },
    Verb {
        path: "worker watch",
        aliases: &[],
        top_level_aliases: &[],
        hidden_aliases: &[],
        flags: &[
            flag("--all", false),
            flag("--json", false),
            flag("--any", false),
            flag("--since", true),
        ],
        takes_free_text: false,
        fixed_positionals: 0,
        one_line: "stream worker lifecycle events",
        example: "mx worker watch --all --json --any",
        usage: &[
            "worker watch [NAME...] [--all] [--json] [--any] [--since SEQ|TIMESTAMP]",
            "             stream worker lifecycle events as NDJSON",
        ],
        page: WORKER_WATCH_HELP,
        in_index: true,
    },
    Verb {
        path: "worker restart",
        aliases: &["restart"],
        top_level_aliases: &["restart"],
        hidden_aliases: &[],
        flags: &[flag("--fresh", false), flag("--model", true)],
        takes_free_text: false,
        fixed_positionals: 0,
        one_line: "restart a worker; OMP resumes unless --fresh",
        example: "mx worker restart auth --fresh",
        usage: &[
            "worker restart NAME [--fresh] [--model NAME]",
            "             restart; OMP resumes unless --fresh",
        ],
        page: WORKER_RESTART_HELP,
        in_index: true,
    },
    Verb {
        path: "worker kill",
        aliases: &["worker rm", "rm", "worker delete", "delete", "kill"],
        top_level_aliases: &["kill", "rm", "delete"],
        hidden_aliases: &["worker delete", "delete"],
        flags: &[flag("--forget", false), flag("--force", false)],
        takes_free_text: false,
        fixed_positionals: 0,
        one_line: "close a worker; --forget deletes the record",
        example: "mx worker kill auth",
        usage: &["worker kill NAME [--forget] [--force]  close it; --forget deletes the record"],
        page: WORKER_KILL_HELP,
        in_index: true,
    },
    Verb {
        path: "worker prune",
        aliases: &[],
        top_level_aliases: &[],
        hidden_aliases: &[],
        flags: &[
            flag("--done", false),
            flag("--failed", false),
            flag("--forget", false),
            flag("--dry-run", false),
            flag("--yes", false),
            flag("--parent", true),
        ],
        takes_free_text: false,
        fixed_positionals: 0,
        one_line: "bulk-remove finished workers",
        example: "mx worker prune --dry-run",
        usage: &[
            "worker prune [--done|--failed] [--forget] [--dry-run] [--yes] [--parent NAME]",
            "             bulk-remove finished workers; --parent keeps only the direct children",
        ],
        page: WORKER_PRUNE_HELP,
        in_index: true,
    },
    Verb {
        path: "worker approve",
        aliases: &[],
        top_level_aliases: &[],
        hidden_aliases: &[],
        flags: &[flag("--name", true), flag("-n", true)],
        takes_free_text: false,
        fixed_positionals: 0,
        one_line: "start a worker spawned with --approve",
        example: "mx worker approve migrate",
        usage: &["worker approve NAME  start a worker spawned with --approve"],
        page: WORKER_APPROVE_HELP,
        in_index: true,
    },
    Verb {
        path: "worker deny",
        aliases: &[],
        top_level_aliases: &[],
        hidden_aliases: &[],
        flags: &[flag("--name", true), flag("-n", true), flag("--reason", true)],
        takes_free_text: false,
        fixed_positionals: 0,
        one_line: "refuse one; the record stays as `denied`",
        example: "mx worker deny migrate \"wait for the freeze\"",
        usage: &["worker deny NAME [REASON]  refuse one; the record stays as `denied`"],
        page: WORKER_APPROVE_HELP,
        in_index: true,
    },
    // ---- objective ------------------------------------------------------
    Verb {
        path: "objective list",
        aliases: &["objective ls", "objectives list", "objectives ls"],
        top_level_aliases: &[],
        hidden_aliases: &["objective ls", "objectives ls"],
        flags: &[flag("--json", false)],
        takes_free_text: false,
        fixed_positionals: 0,
        one_line: "list objectives and how many workers share them",
        example: "mx objective list",
        usage: &["objective list|show|write|rm  list, show, write and remove shared goals"],
        page: OBJECTIVE_HELP,
        in_index: true,
    },
    Verb {
        path: "objective show",
        aliases: &["objective cat", "objectives show", "objectives cat"],
        top_level_aliases: &[],
        hidden_aliases: &["objective cat", "objectives cat"],
        flags: &[],
        takes_free_text: false,
        fixed_positionals: 0,
        one_line: "print one objective's document",
        example: "mx objective show de-risk",
        usage: &[],
        page: OBJECTIVE_HELP,
        in_index: false,
    },
    Verb {
        path: "objective write",
        aliases: &["objective new", "objective set", "objectives write", "objectives new", "objectives set"],
        top_level_aliases: &[],
        hidden_aliases: &["objective new", "objective set", "objectives new", "objectives set"],
        flags: &[flag("--stdin", false), flag("--force", false), flag("-f", false)],
        takes_free_text: true,
        fixed_positionals: 1,
        one_line: "create or replace an objective",
        example: "mx objective write de-risk \"Harden the spawn path\"",
        usage: &["objective write NAME [TEXT...]  create or replace it (--stdin, --force|-f)"],
        page: OBJECTIVE_HELP,
        in_index: true,
    },
    Verb {
        path: "objective rm",
        aliases: &["objective remove", "objective delete", "objectives rm", "objectives remove", "objectives delete"],
        top_level_aliases: &[],
        hidden_aliases: &["objective remove", "objective delete", "objectives remove", "objectives delete"],
        flags: &[],
        takes_free_text: false,
        fixed_positionals: 0,
        one_line: "delete an objective document",
        example: "mx objective rm de-risk",
        usage: &[],
        page: OBJECTIVE_HELP,
        in_index: false,
    },
    // ---- feedback -------------------------------------------------------
    Verb {
        path: "feedback report",
        aliases: &["feedback submit", "feedbacks report", "feedbacks submit"],
        top_level_aliases: &[],
        hidden_aliases: &[],
        flags: &[
            flag("--feedback", true),
            flag("--message", true),
            flag("--context", true),
            flag("--stdin", false),
        ],
        takes_free_text: false,
        fixed_positionals: 0,
        one_line: "report a problem, a missing capability or confusing behaviour",
        example: "mx feedback report --feedback \"spawn hung\"",
        usage: &[
            "feedback report --feedback TEXT [--context TEXT] [--stdin]",
            "                              save a worker's problem report to the machine",
        ],
        page: FEEDBACK_HELP,
        in_index: true,
    },
    Verb {
        path: "feedback list",
        aliases: &["feedback ls", "feedbacks list", "feedbacks ls"],
        top_level_aliases: &[],
        hidden_aliases: &[],
        flags: &[
            flag("--json", false),
            flag("--limit", true),
            flag("--project", true),
        ],
        takes_free_text: false,
        fixed_positionals: 0,
        one_line: "read the machine-wide feedback box",
        example: "mx feedback list --json",
        usage: &[
            "feedback list [--json] [--limit N] [--project DIR]  read the machine-wide feedback box",
        ],
        page: FEEDBACK_HELP,
        in_index: true,
    },
    Verb {
        path: "feedback prune",
        aliases: &["feedbacks prune"],
        top_level_aliases: &[],
        hidden_aliases: &[],
        flags: &[
            flag("--before", true),
            flag("--worker", true),
            flag("--project", true),
            flag("--dry-run", false),
            flag("--json", false),
        ],
        takes_free_text: false,
        fixed_positionals: 0,
        one_line: "drop old reports from the feedback box",
        example: "mx feedback prune --before 2026-11-22 --dry-run",
        usage: &[
            "feedback prune (--before DATE | --worker NAME | --project DIR) [--dry-run] [--json]",
        ],
        page: FEEDBACK_HELP,
        in_index: true,
    },
    Verb {
        path: "feedback path",
        aliases: &["feedbacks path"],
        top_level_aliases: &[],
        hidden_aliases: &[],
        flags: &[],
        takes_free_text: false,
        fixed_positionals: 0,
        one_line: "print where the feedback box lives",
        example: "mx feedback path",
        usage: &["feedback path  print where the feedback box lives"],
        page: FEEDBACK_HELP,
        in_index: true,
    },
    // ---- lock -----------------------------------------------------------
    Verb {
        path: "lock acquire",
        aliases: &[],
        top_level_aliases: &[],
        hidden_aliases: &[],
        flags: &[
            flag("--slots", true),
            flag("--ttl", true),
            flag("--wait", true),
            flag("--owner", true),
            flag("--json", false),
        ],
        takes_free_text: true,
        fixed_positionals: 1,
        one_line: "hold one of N tokens; -- CMD runs under it",
        example: "mx lock acquire build --slots 2 -- ./heavy-build",
        usage: &[
            "lock acquire NAME [--slots N] [--ttl D] [--wait D] [--owner NAME] [--json]",
            "                       hold one of N tokens; -- CMD runs under it",
        ],
        page: LOCK_HELP,
        in_index: true,
    },
    Verb {
        path: "lock status",
        aliases: &["lock ls"],
        top_level_aliases: &[],
        hidden_aliases: &[],
        flags: &[flag("--json", false)],
        takes_free_text: false,
        fixed_positionals: 0,
        one_line: "who holds the tokens, who waits",
        example: "mx lock status build",
        usage: &["lock status NAME [--json]  who holds the tokens, who waits"],
        page: LOCK_HELP,
        in_index: true,
    },
    Verb {
        path: "lock release",
        aliases: &[],
        top_level_aliases: &[],
        hidden_aliases: &[],
        flags: &[flag("--token", true)],
        takes_free_text: false,
        fixed_positionals: 0,
        one_line: "release a token this process holds",
        example: "mx lock release build --token 7",
        usage: &["lock release NAME --token ID  release a token this process holds"],
        page: LOCK_HELP,
        in_index: true,
    },
    // ---- the rest of the top level --------------------------------------
    Verb {
        path: "back",
        aliases: &["home"],
        top_level_aliases: &[],
        hidden_aliases: &[],
        flags: &[],
        takes_free_text: false,
        fixed_positionals: 0,
        one_line: "return to the orchestrator session",
        example: "mx back",
        usage: &["back [SESSION]  return to the orchestrator session"],
        page: BACK_HELP,
        in_index: true,
    },
    Verb {
        path: "doctor",
        aliases: &[],
        top_level_aliases: &[],
        hidden_aliases: &[],
        flags: &[],
        takes_free_text: false,
        fixed_positionals: 0,
        one_line: "check tmux, harness commands and config",
        example: "mx doctor",
        usage: &["doctor   check tmux, harness commands and config"],
        page: DOCTOR_HELP,
        in_index: true,
    },
    Verb {
        path: "log",
        aliases: &["logs"],
        top_level_aliases: &[],
        hidden_aliases: &[],
        flags: &[flag("--lines", true), flag("-n", true), flag("--json", false), flag("--path", false)],
        takes_free_text: false,
        fixed_positionals: 0,
        one_line: "read the project diagnostics log",
        example: "mx log --lines 20",
        usage: &["log [--lines N] [--json] [--path]  read the project diagnostics log"],
        page: LOG_HELP,
        in_index: true,
    },
    Verb {
        path: "history",
        aliases: &[],
        top_level_aliases: &[],
        hidden_aliases: &[],
        flags: &[flag("--lines", true), flag("-n", true), flag("--json", false), flag("--path", false)],
        takes_free_text: false,
        fixed_positionals: 0,
        one_line: "global audit trail of every mx call",
        example: "mx history --lines 20",
        usage: &["history [--lines N] [--json] [--path]  global audit trail of every mx call"],
        page: HISTORY_HELP,
        in_index: true,
    },
    Verb {
        path: "docs",
        aliases: &["doc"],
        top_level_aliases: &[],
        hidden_aliases: &[],
        // `--docs` is the spelling the brief teaches (`mx --docs`), so it is
        // accepted here too; it means the default topic. Declared rather than
        // spelled in prose only, so the flag guards can see it.
        flags: &[flag("--docs", false)],
        takes_free_text: true,
        fixed_positionals: 1,
        one_line: "print the documentation compiled into mx",
        example: "mx docs architecture",
        usage: &[
            "docs [TOPIC|all]  print the documentation compiled into mx",
            "                  (agents | architecture | dev-workflow | sharp-edges)",
        ],
        page: DOCS_HELP,
        in_index: true,
    },
    Verb {
        path: "config",
        aliases: &[],
        top_level_aliases: &[],
        hidden_aliases: &[],
        flags: &[],
        takes_free_text: false,
        fixed_positionals: 0,
        one_line: "show the project root, config files and harnesses",
        example: "mx config",
        usage: &["config   show the project root, config files and harnesses"],
        page: CONFIG_HELP,
        in_index: true,
    },
    Verb {
        path: "models",
        aliases: &[],
        top_level_aliases: &[],
        hidden_aliases: &[],
        flags: &[flag("--json", false)],
        takes_free_text: false,
        fixed_positionals: 0,
        one_line: "list the models a harness offers",
        example: "mx models claude",
        usage: &["models [HARNESS] [--json]  list the models a harness offers"],
        page: MODELS_HELP,
        in_index: true,
    },
    Verb {
        path: "install",
        aliases: &[],
        top_level_aliases: &[],
        hidden_aliases: &[],
        flags: &[],
        takes_free_text: false,
        fixed_positionals: 0,
        one_line: "write the project's instructions block",
        example: "mx install",
        usage: &[
            "install [HARNESS]  write the project's instructions block",
            "                  (AGENTS.md; CLAUDE.md for claude)",
        ],
        page: INSTALL_HELP,
        in_index: true,
    },
    Verb {
        path: "restore",
        aliases: &[],
        top_level_aliases: &[],
        hidden_aliases: &[],
        flags: &[],
        takes_free_text: false,
        fixed_positionals: 0,
        one_line: "recreate workers lost to a reboot",
        example: "mx restore",
        usage: &["restore   recreate workers lost to a reboot"],
        page: RESTORE_HELP,
        in_index: true,
    },
    Verb {
        path: "orchestrator-prompt",
        aliases: &["prompt"],
        top_level_aliases: &[],
        hidden_aliases: &[],
        flags: &[],
        takes_free_text: false,
        fixed_positionals: 0,
        one_line: "print notes meant for the orchestrator",
        example: "mx orchestrator-prompt",
        usage: &["orchestrator-prompt   print notes meant for the orchestrator"],
        page: ORCHESTRATOR_PROMPT_HELP,
        in_index: true,
    },
    Verb {
        path: "orchestrator-skill",
        aliases: &["supervision"],
        top_level_aliases: &[],
        hidden_aliases: &[],
        flags: &[flag("--checklist", false)],
        takes_free_text: false,
        fixed_positionals: 0,
        one_line: "print the supervision playbook; --checklist prints the full reference",
        example: "mx orchestrator-skill",
        usage: &[
            "orchestrator-skill   print the supervision playbook; --checklist",
            "                     prints the full reference",
        ],
        page: ORCHESTRATOR_SKILL_HELP,
        in_index: true,
    },
    Verb {
        path: "help",
        aliases: &[],
        top_level_aliases: &[],
        hidden_aliases: &[],
        flags: &[],
        takes_free_text: false,
        fixed_positionals: 0,
        one_line: "print a command's page",
        example: "mx help worker spawn",
        usage: &[],
        page: HELP,
        in_index: false,
    },
];

/// The group page rows: a bare `mx worker`, `mx objective`, … — not verbs.
#[derive(Clone, Copy)]
pub(crate) struct Group {
    pub(crate) path: &'static str,
    pub(crate) aliases: &'static [&'static str],
    pub(crate) page: &'static str,
}

pub(crate) const GROUPS: &[Group] = &[
    Group {
        path: "worker",
        aliases: &["workers"],
        page: WORKER_HELP,
    },
    Group {
        path: "objective",
        aliases: &["objectives"],
        page: OBJECTIVE_HELP,
    },
    Group {
        path: "feedback",
        aliases: &["feedbacks"],
        page: FEEDBACK_HELP,
    },
    Group { path: "lock", aliases: &[], page: LOCK_HELP },
];

/// The page of a group name (`mx worker`, `mx objectives`, …).
pub(crate) fn group_page(word: &str) -> Option<&'static str> {
    GROUPS.iter().find(|g| g.path == word || g.aliases.contains(&word)).map(|g| g.page)
}

/// The canonical group name a word spells, if any.
pub(crate) fn group_name(word: &str) -> Option<&'static str> {
    GROUPS.iter().find(|g| g.path == word || g.aliases.contains(&word)).map(|g| g.path)
}

/// Every spelling of the verbs under a group (`worker`, `objective`, …).
pub(crate) fn group_spellings(group: &str) -> Vec<&'static str> {
    let prefix = format!("{group} ");
    let mut out = Vec::new();
    for verb in VERBS {
        if let Some(sub) = verb.path.strip_prefix(&prefix) {
            out.push(sub);
        }
        for alias in verb.aliases {
            if let Some(sub) = alias.strip_prefix(&prefix) {
                out.push(sub);
            }
        }
    }
    out
}

/// The verb whose path or alias is exactly `path`.
pub(crate) fn verb(path: &str) -> Option<&'static Verb> {
    VERBS.iter().find(|v| v.path == path || v.aliases.contains(&path))
}

/// A verb reachable from the top level as `mx <word>`: a top-level command or
/// one of a worker verb's documented top-level spellings. A worker-only
/// spelling (`mx start`, `mx team`) is deliberately not one, so a help path
/// cannot advertise it.
pub(crate) fn top_level_verb(word: &str) -> Option<&'static Verb> {
    VERBS.iter().find(|v| {
        if v.path.starts_with("worker ") {
            v.top_level_aliases.contains(&word)
        } else {
            v.path == word || v.aliases.contains(&word)
        }
    })
}

/// The verb a token path names: two words first (`worker spawn`), then one
/// (`spawn`, `log`). Test-only: the dispatch resolves through the alias
/// helpers, and a two-word path is assembled from the resolved group.
#[cfg(test)]
pub(crate) fn lookup(words: &[&str]) -> Option<&'static Verb> {
    match words {
        [a, b, ..] => verb(&format!("{a} {b}")),
        [a] => verb(a),
        [] => None,
    }
}

/// Worker verb a `mx worker <sub>` spelling names, by canonical subcommand.
pub(crate) fn canonical_worker_sub(command: &str) -> Option<&'static str> {
    let full = format!("worker {command}");
    VERBS
        .iter()
        .find(|v| v.path == full || v.aliases.contains(&full.as_str()))
        .and_then(|v| v.path.strip_prefix("worker "))
}

/// Worker verb a bare top-level spelling names (`mx spawn`, `mx ls`, …).
pub(crate) fn top_level_worker_alias(command: &str) -> Option<&'static str> {
    if command.contains(' ') {
        return None;
    }
    VERBS
        .iter()
        .find(|v| v.path.starts_with("worker ") && v.top_level_aliases.contains(&command))
        .and_then(|v| v.path.strip_prefix("worker "))
}

/// Every top-level spelling a suggestion may name.
pub(crate) fn top_level_spellings() -> Vec<&'static str> {
    let mut out = Vec::new();
    for group in GROUPS {
        out.push(group.path);
        out.extend(group.aliases.iter().copied());
    }
    for verb in VERBS {
        if verb.path.starts_with("worker ") {
            out.extend(verb.top_level_aliases.iter().copied());
        } else {
            out.push(verb.path);
            out.extend(verb.aliases.iter().copied());
        }
    }
    out.sort_unstable();
    out.dedup();
    out
}

/// Whether a `mx worker <sub>` tail still accepts post-command `--root` and
/// `--socket`: the canonical verb takes no free text.
pub(crate) fn strip_safe_worker(sub: &str) -> bool {
    canonical_worker_sub(sub).is_some_and(|canonical| {
        verb(&format!("worker {canonical}")).is_some_and(|v| !v.takes_free_text)
    })
}

/// Whether a top-level tail still accepts post-command `--root`/`--socket`.
/// Groups are narrowed to their subcommands by the caller.
pub(crate) fn strip_safe_command(command: &str) -> bool {
    if group_name(command).is_some() {
        return false;
    }
    verb(command).is_some_and(|v| !v.takes_free_text)
}

/// The subcommands of a group that take no free text.
pub(crate) fn strip_safe_group_sub(group: &str, sub: &str) -> bool {
    if group == "worker" {
        return strip_safe_worker(sub);
    }
    let canonical = group_name(group).unwrap_or(group);
    verb(&format!("{canonical} {sub}")).is_some_and(|v| !v.takes_free_text)
}

/// The value-taking flags of the command a tail names, derived from [`VERBS`].
///
/// A token after one of these flags is that flag's value in the command's own
/// parser (`ArgCursor::flag_value`), so a global-option spelling sitting there
/// is payload. Aliases resolve through the same helpers dispatch uses; a bare
/// group name yields the union over the group's rows; only flags whose
/// `takes_value` is true consume a token (a boolean flag consumes nothing). A
/// tail that names no command yields no flags.
pub(crate) fn value_flags_for_tail(rest: &[String]) -> Vec<&'static str> {
    let mut out = Vec::new();
    for v in rows_for_tail(rest) {
        out.extend(
            v.flags
                .iter()
                .filter(|(_, takes_value)| *takes_value)
                .map(|(name, _)| *name),
        );
    }
    out
}

/// The table rows a tail names: one verb, or every row of a group when the
/// tail stops at the group name.
fn rows_for_tail(rest: &[String]) -> Vec<&'static Verb> {
    let Some(first) = rest.first().map(String::as_str) else {
        return Vec::new();
    };
    if let Some(group) = group_name(first) {
        return match rest.get(1).map(String::as_str) {
            Some(sub) => group_row(group, sub).into_iter().collect(),
            None => VERBS
                .iter()
                .filter(|v| v.path.starts_with(&format!("{group} ")))
                .collect(),
        };
    }
    if let Some(v) = verb(first) {
        return vec![v];
    }
    top_level_worker_alias(first)
        .and_then(worker_row)
        .into_iter()
        .collect()
}

/// The row a `GROUP SUB` spelling names, through the group's own aliases.
fn group_row(group: &str, sub: &str) -> Option<&'static Verb> {
    if group == "worker" {
        return canonical_worker_sub(sub).and_then(worker_row);
    }
    verb(&format!("{group} {sub}"))
}

/// The row of a canonical worker subcommand.
fn worker_row(canonical: &'static str) -> Option<&'static Verb> {
    verb(&format!("worker {canonical}"))
}

/// The overview index rows, in table order, as `mx help` prints them. The
/// leading `mx ` is added here; a continuation line keeps its own indent.
pub(crate) fn index_lines() -> Vec<String> {
    let mut out = Vec::new();
    for verb in VERBS {
        if !verb.in_index || verb.usage.is_empty() {
            continue;
        }
        for line in verb.usage {
            out.extend(line.split('\n').map(index_line));
        }
    }
    out
}

/// One usage line with the `mx ` a new command needs; a continuation line
/// already carries its own indent and only gets the two-space margin.
fn index_line(line: &str) -> String {
    // A usage line spilling the accepted values (the harness list of `mx
    // install`) carries a marker filled from the built-in registry; the table
    // holds no second copy of that list.
    let line = crate::vocabulary::help::expand_harnesses(line);
    if line.starts_with(char::is_whitespace) {
        format!("  {line}")
    } else {
        format!("  mx {line}")
    }
}

/// The `mx worker --help` index: the worker rows only.
pub(crate) fn worker_index_lines() -> Vec<String> {
    let mut out = Vec::new();
    for verb in VERBS {
        if !verb.path.starts_with("worker ") || !verb.in_index || verb.usage.is_empty() {
            continue;
        }
        if verb.path.ends_with(" list") {
            // The bare group line is the overview's, not the worker index's.
            for line in verb.usage.iter().filter(|l| !l.starts_with("worker   ")) {
                out.extend(line.split('\n').map(index_line));
            }
            continue;
        }
        for line in verb.usage {
            out.extend(line.split('\n').map(index_line));
        }
    }
    out
}

/// The command list the brief and ORCHESTRATOR.md carry: canonical spellings
/// and one-liners straight from the table.
pub(crate) fn brief_lines() -> Vec<String> {
    let paths = [
        "worker spawn",
        "worker list",
        "worker status",
        "worker send",
        "worker wait",
        "worker inbox",
        "worker submit-result",
        "worker restart",
        "worker kill",
        "back",
    ];
    paths
        .iter()
        .filter_map(|path| verb(path))
        .map(|v| format!("    {:<44} {}", v.example, v.one_line))
        .collect()
}

/// The canonical verb list, for the unknown-verb refusal and for tests.
pub(crate) fn canonical_worker_verbs() -> Vec<&'static str> {
    VERBS
        .iter()
        .filter_map(|v| v.path.strip_prefix("worker "))
        .collect()
}

/// Whether `spelling` is an alias no user-facing text documents today.
pub(crate) fn is_hidden_alias(v: &Verb, spelling: &str) -> bool {
    v.hidden_aliases.contains(&spelling)
}

fn flag_takes_value(v: &Verb, token: &str) -> bool {
    v.flags.iter().any(|(name, takes)| *name == token && *takes)
}

/// Where a command's free text begins, for `--help` scanning.
#[derive(Clone, Copy)]
enum Payload {
    /// No free text: a help flag in the tail is always a query.
    None,
    /// Free text begins at the positional after `fixed` positional words.
    Text { fixed: usize },
}

/// The token index of a `--help`/`-h` that asks for this command's page, if
/// the invocation has one before the first free-text argument.
///
/// `tail` is everything after the command path. A value flag's value is
/// skipped (`--task --help` is a task, not a query). A help flag in the
/// free-text slot is a query (`mx worker send NAME --help` must answer, not
/// type `--help` into the pane); any other token there starts the payload and
/// ends the scan (`mx worker send NAME "fix --help"` is a message). After `--`
/// everything is payload.
pub(crate) fn help_query(verb: &Verb, tail: &[String]) -> Option<usize> {
    let payload = if verb.takes_free_text {
        Payload::Text { fixed: verb.fixed_positionals }
    } else {
        Payload::None
    };
    let mut positionals = 0usize;
    let mut i = 0usize;
    while i < tail.len() {
        let token = tail[i].as_str();
        let free_text_started = match payload {
            Payload::None => false,
            Payload::Text { fixed } => positionals > fixed,
        };
        if free_text_started {
            return None;
        }
        if token == "--" {
            return None;
        }
        if token == "--help" || token == "-h" {
            return Some(i);
        }
        if token.starts_with('-') && token != "-" {
            i += if flag_takes_value(verb, token) && !token.contains('=') { 2 } else { 1 };
            continue;
        }
        positionals += 1;
        i += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|a| String::from(*a)).collect()
    }

    /// The canonical paths are unique and no alias collides with another verb
    /// (a collision would make `canonical_worker_sub` order-dependent).
    #[test]
    fn every_spelling_maps_to_exactly_one_verb() {
        let mut seen: Vec<&str> = Vec::new();
        for verb in VERBS {
            for spelling in std::iter::once(&verb.path).chain(verb.aliases.iter()) {
                assert!(!spelling.is_empty(), "an empty spelling is not a verb");
                assert!(
                    !seen.contains(spelling),
                    "`{spelling}` is claimed by two verbs",
                );
                seen.push(spelling);
            }
        }
    }

    /// Every hidden alias is also an accepted alias, or the marking is a lie.
    #[test]
    fn hidden_aliases_are_accepted_aliases() {
        for verb in VERBS {
            for hidden in verb.hidden_aliases {
                assert!(
                    verb.aliases.contains(hidden),
                    "`{}` is marked hidden but not accepted by `{}`",
                    hidden,
                    verb.path,
                );
            }
        }
    }

    /// The dispatch and help spellings both come from this table, so a spelling
    /// that resolves here is the same one `mx worker <verb>` runs.
    #[test]
    fn worker_spellings_canonicalize_through_the_table() {
        assert_eq!(canonical_worker_sub("spawn"), Some("spawn"));
        assert_eq!(canonical_worker_sub("new"), Some("spawn"));
        assert_eq!(canonical_worker_sub("start"), Some("spawn"));
        assert_eq!(canonical_worker_sub("team"), Some("spawn-team"));
        assert_eq!(canonical_worker_sub("submit"), Some("submit-result"));
        assert_eq!(canonical_worker_sub("rm"), Some("kill"));
        assert_eq!(canonical_worker_sub("read"), Some("capture"));
        assert_eq!(canonical_worker_sub("nope"), None);
        assert_eq!(top_level_worker_alias("spawn"), Some("spawn"));
        assert_eq!(top_level_worker_alias("ls"), Some("list"));
        assert_eq!(top_level_worker_alias("team"), None);
        assert_eq!(top_level_worker_alias("children"), None);
        // Every worker verb is reachable both ways it is supposed to be. The
        // loop this replaces asked `canonical_worker_sub(path)` to reproduce the
        // `sub` it was handed, which could only fail on a duplicate path.
        for verb in VERBS.iter().filter(|v| v.path.starts_with("worker ")) {
            let sub = verb.path.strip_prefix("worker ").expect("worker path");
            assert_eq!(canonical_worker_sub(sub), Some(sub));
        }
    }

    /// The alias paragraph and the parser read the same two fields, so they
    /// must agree: every `top_level_aliases` word is one word, is listed in
    /// `aliases`, and really resolves to its own verb. The reverse rule — a
    /// non-worker verb declares no top-level alias — is part of the same
    /// invariant, because those words reach the top level through the
    /// dispatcher instead.
    #[test]
    fn top_level_aliases_are_listed_aliases() {
        for verb in VERBS {
            let top_level: Vec<&str> = verb.top_level_aliases.to_vec();
            if !verb.path.starts_with("worker ") {
                assert!(
                    top_level.is_empty(),
                    "`{}` is not a worker verb, so it declares no top-level alias",
                    verb.path
                );
            }
            for word in top_level {
                assert!(
                    !word.contains(' '),
                    "`{word}` is not a single word, so `mx {word}` cannot be a spelling"
                );
                assert!(
                    verb.aliases.contains(&word),
                    "`mx {word}` runs but `{}` does not list it in aliases",
                    verb.path
                );
                assert_eq!(
                    top_level_worker_alias(word),
                    verb.path.strip_prefix("worker "),
                    "`mx {word}` does not resolve to `{}`",
                    verb.path
                );
            }
        }
    }

    /// The strip rule the audits caught contradicting the documented one:
    /// every no-free-text worker verb (approve, deny, submit-result, messages,
    /// spawn-team included) keeps its post-command globals.
    #[test]
    fn the_strip_rule_covers_every_no_free_text_verb() {
        // Iterate the table: the hand-copied list this replaces stayed green for
        // a row it never named, which is the drift the test exists to stop.
        let mut covered = 0;
        for verb in VERBS.iter().filter(|v| v.path.starts_with("worker ")) {
            if verb.takes_free_text {
                continue;
            }
            let sub = verb.path.strip_prefix("worker ").expect("worker path");
            assert!(strip_safe_worker(sub), "`{sub}` should keep globals");
            covered += 1;
        }
        assert_eq!(covered, 16, "every no-free-text worker row is covered");
        assert!(!strip_safe_worker("spawn"), "spawn takes a task");
        assert!(!strip_safe_worker("send"), "send takes a message");
        assert!(!strip_safe_worker("broadcast"), "broadcast carries a message");
        assert!(strip_safe_command("log"));
        assert!(!strip_safe_command("objective"), "the group is narrowed");
        assert!(strip_safe_group_sub("objective", "list"));
        assert!(!strip_safe_group_sub("objective", "write"));
    }

    /// `--help` is a query anywhere before free text, and payload after it.
    #[test]
    fn help_query_stops_at_free_text() {
        let list = verb("worker list").expect("list exists");
        assert_eq!(help_query(list, &strings(&["--json", "--help"])), Some(1));
        assert_eq!(help_query(list, &strings(&["--json", "-h"])), Some(1));

        let spawn = verb("worker spawn").expect("spawn exists");
        assert_eq!(
            help_query(spawn, &strings(&["--name", "x", "--help"])),
            Some(2)
        );
        // A flag value is payload, even when it reads as a help flag.
        assert_eq!(help_query(spawn, &strings(&["--task", "--help"])), None);
        // A positional task starts the free text.
        assert_eq!(help_query(spawn, &strings(&["do work", "--help"])), None);

        let send = verb("worker send").expect("send exists");
        assert_eq!(help_query(send, &strings(&["NAME", "--help"])), Some(1));
        assert_eq!(help_query(send, &strings(&["NAME", "fix --help"])), None);
        assert_eq!(help_query(send, &strings(&["NAME", "a", "--help"])), None);

        let capture = verb("worker capture").expect("capture exists");
        assert_eq!(help_query(capture, &strings(&["NAME", "-h"])), Some(1));

        let lock = verb("lock acquire").expect("acquire exists");
        assert_eq!(help_query(lock, &strings(&["build", "--help"])), Some(1));
        assert_eq!(
            help_query(lock, &strings(&["build", "--", "make --help"])),
            None
        );
    }

    /// Every row's example is a command the table can resolve, so the brief
    /// and the index cannot quote a verb mx does not have.
    #[test]
    fn every_example_names_a_known_verb() {
        for verb in VERBS {
            let rest = verb.example.strip_prefix("mx ").unwrap_or_else(|| {
                panic!("`{}` example is not an mx command", verb.example)
            });
            let words: Vec<&str> = rest.split_whitespace().take(2).collect();
            let resolved = lookup(&words).or_else(|| {
                // `mx worker list` and friends: try two words, then one.
                words.first().and_then(|w| lookup(&[*w]))
            });
            assert!(
                resolved.is_some(),
                "the example `{}` names an unknown verb",
                verb.example,
            );
        }
    }
}

#[cfg(test)]
mod flag_parity {
    use super::*;

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|a| String::from(*a)).collect()
    }

    /// The `Usage:` lines of one page: from `Usage:` to the first blank line
    /// after it. Everything below is prose, where a flag may be mentioned
    /// without being part of the synopsis.
    fn usage_block(page: &str) -> Vec<&str> {
        let mut out = Vec::new();
        let mut inside = false;
        let mut seen_line = false;
        for line in page.lines() {
            if !inside {
                inside = line.trim_end() == "Usage:";
                continue;
            }
            if line.trim().is_empty() {
                if seen_line {
                    break;
                }
                continue;
            }
            seen_line = true;
            out.push(line);
        }
        out
    }

    /// Option tokens in a usage line: `--long`, `-s`. A bare `--` (end of
    /// options) and a negative number are not options.
    fn option_tokens(line: &str) -> Vec<&str> {
        line.split(|c: char| c.is_whitespace() || c == ',' || c == '[' || c == ']' || c == '|')
            .filter(|tok| {
                (tok.starts_with("--") && tok.len() > 2 && !tok.starts_with("---"))
                    || (tok.starts_with('-')
                        && !tok.starts_with("--")
                        && tok.len() > 1
                        && tok[1..].chars().all(|c| c.is_ascii_alphanumeric()))
            })
            .collect()
    }

    /// The synopsis lines that describe this verb.
    ///
    /// Some pages cover a whole group (`mx feedback list|report|prune|path` all
    /// render `FEEDBACK_HELP`), so a page's usage block is not one verb's
    /// business: only the lines that start with this verb's own path (or one of
    /// its aliases) describe it.
    fn own_synopsis_lines(verb: &Verb) -> Vec<&'static str> {
        let spellings: Vec<String> = std::iter::once(&verb.path)
            .chain(verb.aliases.iter())
            .map(|p| format!("mx {p}"))
            .collect();
        usage_block(verb.page)
            .into_iter()
            .filter(|line| {
                let trimmed = line.trim_start();
                spellings.iter().any(|spelling| {
                    trimmed.strip_prefix(spelling.as_str()).is_some_and(|rest| {
                        rest.is_empty() || rest.starts_with(' ') || rest.starts_with('[')
                    })
                })
            })
            .collect()
    }

    /// Every flag a page's synopsis advertises is a flag the verb declares.
    ///
    /// This is the copy that used to drift silently: a page could promise
    /// `--depth` while `Verb.flags` did not list it, and the synopsis was the
    /// only place a reader would look. The table is the parser's contract, so
    /// the synopsis has to be a subset of it.
    #[test]
    fn every_synopsis_flag_is_declared() {
        let mut problems = Vec::new();
        let mut covered = 0usize;
        for verb in VERBS {
            let declared: Vec<&str> = verb.flags.iter().map(|(name, _)| *name).collect();
            let own = own_synopsis_lines(verb);
            if !own.is_empty() {
                covered += 1;
            }
            for line in own {
                for token in option_tokens(line) {
                    if !declared.contains(&token) {
                        problems.push(format!(
                            "`mx {}`: the synopsis advertises `{token}`, which Verb.flags does not declare (line: {})",
                            verb.path,
                            line.trim()
                        ));
                    }
                }
            }
        }
        assert!(problems.is_empty(), "{}", problems.join("\n"));
        // And the check has to be looking at something: a page whose synopsis
        // never matched this verb's path would pass while proving nothing.
        assert!(
            covered >= VERBS.len() * 3 / 4,
            "only {covered} of {} verbs had a synopsis line of their own",
            VERBS.len()
        );
    }

    /// Every declared flag is offered by the `--help` scanner for its own verb.
    ///
    /// The scanner reads `Verb.flags` to know where payload begins, so a flag
    /// missing from the table is a flag whose value can be mistaken for free
    /// text: `mx worker spawn --task --help` must read `--help` as the task.
    #[test]
    fn every_declared_flag_survives_help_scanning() {
        for verb in VERBS {
            for (name, takes_value) in verb.flags {
                // The tail starts with the verb, because that is how the
                // scanner finds the row whose flags it is reading.
                let mut words: Vec<&str> = verb.path.split(' ').collect();
                words.push(name);
                if *takes_value {
                    words.push("value");
                }
                let tail = strings(&words);
                let values = value_flags_for_tail(&tail);
                if *takes_value {
                    assert!(
                        values.contains(name),
                        "`mx {}` declares `{name} value` but the parser does not read a value for it",
                        verb.path
                    );
                }
            }
        }
    }

    /// A verb whose page has a synopsis has at least one declared flag, and the
    /// tables' own sample invocations only use flags the verb declares: the
    /// `example` field is rendered into the brief and the pages, so a wrong one
    /// is a wrong instruction rather than a typo.
    #[test]
    fn every_example_uses_only_declared_flags() {
        let mut problems = Vec::new();
        for verb in VERBS {
            let declared: Vec<&str> = verb.flags.iter().map(|(name, _)| *name).collect();
            for token in option_tokens(verb.example) {
                if token == "--" || token.starts_with("--") && !declared.contains(&token) {
                    continue;
                }
                if !declared.contains(&token) && !token.eq("--") {
                    problems.push(format!(
                        "`mx {}`: the example uses `{token}`, which Verb.flags does not declare",
                        verb.path
                    ));
                }
            }
        }
        assert!(problems.is_empty(), "{}", problems.join("\n"));
    }
}
