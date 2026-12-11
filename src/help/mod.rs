//! The static help pages. They answer before any config loads or filesystem
//! access, so a broken project cannot hide the documentation an agent asked
//! for.
//!
//! The pages themselves are split by command family: [`commands`] holds the
//! top-level `mx <command>` pages, [`worker`] the `mx worker` subcommands other
//! than spawn, and [`spawn`] the two spawn pages. This module keeps the index,
//! the subcommand table and the lookup that maps a command path to a page.

mod commands;
mod spawn;
mod worker;

use commands::LOG_HELP;
pub(crate) use commands::{
    BACK_HELP, CONFIG_HELP, DASHBOARD_HELP, DOCTOR_HELP, FEEDBACK_HELP, HISTORY_HELP, INIT_HELP,
    INSTALL_HELP, LOCK_HELP, MASTER_HELP, MCP_HELP, MODELS_HELP, OBJECTIVE_HELP,
    ORCHESTRATOR_PROMPT_HELP, ORCHESTRATOR_SKILL_HELP, RESTORE_HELP,
};
use worker::{WORKER_HELP, WORKER_SUBS};

pub(crate) const HELP: &str = r#"mx — workers in isolated harness sessions

Usage:
  mx | mx tui | mx dashboard open the worker dashboard
  mx master                  browse every project's workers from one screen
  mx init                    create .mx/config.toml
  mx worker list [--json]    list workers and their sessions
  mx worker children [NAME] [--json] [--depth N]  list a worker's children
  mx worker spawn --name NAME [--harness H] [--task TEXT] [-d DIR]
                    [--model NAME]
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
  mx worker status done     (from a worker: writes its own status)
  mx worker submit-result [--ok|--fail|--error] [--summary TEXT]
                             record a result and set the status
  mx objective list|show|write|rm  the shared goal a team answers to
  mx feedback report --feedback TEXT [--context TEXT]
                              save a worker's problem report to the machine
  mx feedback list [--json] [--limit N]  read the machine-wide feedback box
  mx feedback prune (--before DATE | --worker NAME) [--dry-run]
                             drop old reports from the feedback box
  mx feedback path            print where the feedback box lives
  mx worker wait [NAME...] [--objective NAME]  wait until they finish
  mx worker restart NAME [--fresh] [--mx-tools ...]
                             [--model N]  restart; OMP resumes unless --fresh
  mx worker kill NAME [--forget] [--force]  close it; --forget deletes the record
  mx worker prune [--done|--failed] [--forget] [--dry-run] [--yes] [--parent NAME]
                             bulk-remove finished workers, optionally one subtree
  mx worker approve NAME      start a worker spawned with --approve
  mx worker deny NAME [REASON] refuse one; the record stays as `denied`
  mx lock acquire NAME [--slots N] [--ttl D] [--wait D] [--owner NAME]
                             hold one of N tokens; -- CMD runs under it
  mx lock status NAME [--json]  who holds the tokens, who waits (alias: ls)
  mx lock release NAME --token ID  release a token this process holds
  mx back                    return to the orchestrator session
  mx doctor                  check tmux, harness commands and config
  mx log [--lines N]         read the project diagnostics log
  mx history [--lines N]     global audit trail of every mx call and error
  mx config                  show the project root, config files and harnesses
  mx mcp                     run the MCP server on stdio (used by harnesses)
  mx mcp install             prepare native MCP wiring for each harness
  mx models [HARNESS] [--json]  list the models a harness offers
  mx install claude|codex|omp|pi|freepi|opencode|unharnessed
                                        install mx into the harness's own config
  mx restore                 recreate workers lost to a reboot
  mx orchestrator-prompt     print notes meant for the orchestrator
  mx orchestrator-skill      print the supervision playbook; --checklist
                              prints the full reference

Exit codes:
  0  success. An error prints "mx: ..." on stderr and exits 1. Some commands
     also exit 1 after producing their report, when the work the report
     describes did not complete:
  mx worker wait          1 when the timeout is reached with workers still
                             pending, or a seen worker disappeared during
                             the wait (0 on finish, an --idle settle, or a
                             wedged worker reported under errors:)
  mx worker broadcast     1 when nothing was delivered
  mx worker spawn-team    1 when no member started, any member failed, or a
                             stream stopped early (members deferred)
  mx worker submit-result 1 when the recorded result is --fail/--error
                             (the line is still written; --ok exits 0)
  mx doctor               1 when it found problems ("N problem(s) found")
  mx lock acquire -- CMD  mx exits with CMD's own exit code

Global options:
  --root DIR                 project root (default: current directory)
  --socket NAME              tmux socket
  --version, -V              print the build identity

Examples:
  mx worker spawn --name auth --harness claude --task "Audit the auth flow"
  mx worker spawn --name tests --harness codex --task "Add tests for parser.rs"
  mx worker spawn --name audit --mx-tools parent-only \
      --task "Read the config and report to me"
  mx objective write de-risk-mx "Harden the spawn path" --force
  mx worker spawn --name api --objective de-risk-mx --task "Audit spawn"
  mx worker open auth

`--mx-tools` limits which mx tools the worker may call: `all`, `parent-only`,
or a comma-separated list such as `message_parent,read_worker`.

The old top-level spellings still work as aliases: `mx list` (or `ls`),
`mx spawn` (or `new`), `mx open` (or `attach`, `go`), `mx send`,
`mx capture` (or `tail`), `mx read`, `mx message`, `mx wait`, `mx status`,
`mx restart`, `mx kill` (or `rm`, `delete`) and `mx back` (or `home`).
`mx inbox`, `mx children`, `mx submit-result` and `mx spawn-team` have no
top-level alias; use `mx worker inbox|children|submit-result|spawn-team`.

Every command answers --help: mx worker spawn --help prints that command's
options, and mx help COMMAND prints the same page.
"#;

/// Which aliases a worker subcommand also accepts as a bare `mx <alias>`.
pub(crate) enum TopAliases {
    /// Worker-only: `mx <alias>` is unknown.
    No,
    /// The bare command accepts the same aliases as `mx worker <alias>`.
    Same,
    /// The bare command accepts a narrower set (e.g. `start` is worker-only).
    Only(&'static [&'static str]),
}

/// Map a command path to its help page. "None" means the path is not a
/// command mx knows, and the caller falls back to the generic overview.
pub(crate) fn command_help(path: &[&str]) -> Option<String> {
    let first = path.first().copied()?;
    let second = path.get(1).copied();
    let page = match (first, second) {
        ("worker" | "workers", sub) => sub
            .and_then(|s| WORKER_SUBS.iter().find(|w| w.worker.contains(&s)))
            .map_or(WORKER_HELP, |w| w.page),
        ("objective" | "objectives", _) => OBJECTIVE_HELP,
        ("feedback" | "feedbacks", _) => FEEDBACK_HELP,
        ("lock", _) => LOCK_HELP,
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
        // Top-level alias for a worker subcommand: `mx <alias>`.
        _ => {
            WORKER_SUBS
                .iter()
                .find(|w| match &w.top {
                    TopAliases::No => false,
                    TopAliases::Same => w.worker.contains(&first),
                    TopAliases::Only(aliases) => aliases.contains(&first),
                })?
                .page
        }
    };
    Some(page.to_string())
}

/// Subcommands of the group commands, for strict help-path validation
/// (CLI-02). Kept next to the lookup so a new subcommand is one line here.
const OBJECTIVE_SUBS: &[&str] = &["list", "ls", "show", "cat", "write", "new", "set", "rm", "remove", "delete"];
const FEEDBACK_SUBS: &[&str] = &["report", "submit", "list", "ls", "path", "prune"];
const LOCK_SUBS: &[&str] = &["acquire", "release", "status", "ls"];

/// The refusal for a help path mx does not know (CLI-02): `mx help typo` and
/// `mx worker typo --help` used to print a general page with exit 0, which
/// reads as success for a command that does not exist. Returns `None` for a
/// known path — including the bare prefix (`mx help`, `mx worker --help`),
/// which keeps the general overview — and `Some(error)` otherwise, with a
/// did-you-mean suggestion when a candidate is close to the typo.
pub(crate) fn unknown_help_error(path: &[&str]) -> Option<String> {
    // A trailing help flag asks for the page of the path before it, so
    // `mx help worker spawn --help` is the same request as `mx help worker spawn`.
    let full = path;
    let mut end = path.len();
    while end > 0 && matches!(path[end - 1], "--help" | "-h") {
        end -= 1;
    }
    if end == 0 {
        return None;
    }
    let path = &path[..end];
    let first = path[0];
    let second = path.get(1).copied();
    let known = match first {
        "worker" | "workers" => second
            .is_none_or(|s| WORKER_SUBS.iter().any(|w| w.worker.contains(&s))),
        "objective" | "objectives" => {
            second.is_none_or(|s| OBJECTIVE_SUBS.contains(&s))
        }
        "feedback" | "feedbacks" => second.is_none_or(|s| FEEDBACK_SUBS.contains(&s)),
        "lock" => second.is_none_or(|s| LOCK_SUBS.contains(&s)),
        "init" | "log" | "logs" | "history" | "install" | "doctor" | "config" | "restore"
        | "models" | "mcp" | "tui" | "dashboard" | "master" | "back" | "home"
        | "orchestrator-prompt" | "prompt" | "orchestrator-skill" | "supervision" | "help" => {
            true
        }
        _ => WORKER_SUBS.iter().any(|w| match &w.top {
            TopAliases::No => false,
            TopAliases::Same => w.worker.contains(&first),
            TopAliases::Only(aliases) => aliases.contains(&first),
        }),
    };
    // command_help reads only the first two tokens, so that is the longest
    // known path; a third one (`mx help worker spawn typo`) is a typo.
    if known && path.len() <= 2 {
        return None;
    }
    // Suggest within the group the user was already addressing, else among
    // the top-level commands (canonical names first, then worker aliases).
    let (token, prefix, candidates): (&str, String, Vec<&'static str>) = match (first, second) {
        ("worker" | "workers", Some(s)) => (
            s,
            "mx worker ".to_string(),
            WORKER_SUBS.iter().flat_map(|w| w.worker.iter().copied()).collect(),
        ),
        ("objective" | "objectives", Some(s)) => {
            (s, "mx objective ".to_string(), OBJECTIVE_SUBS.to_vec())
        }
        ("feedback" | "feedbacks", Some(s)) => {
            (s, "mx feedback ".to_string(), FEEDBACK_SUBS.to_vec())
        }
        ("lock", Some(s)) => (s, "mx lock ".to_string(), LOCK_SUBS.to_vec()),
        _ => {
            let mut names: Vec<&'static str> = vec![
                "worker", "objective", "feedback", "lock", "init", "log", "history", "install",
                "doctor", "config", "restore", "models", "mcp", "tui", "dashboard", "master",
                "back", "home", "orchestrator-prompt", "prompt", "orchestrator-skill",
                "supervision", "help",
            ];
            for w in WORKER_SUBS {
                match &w.top {
                    TopAliases::Same => names.extend(w.worker.iter().copied()),
                    TopAliases::Only(aliases) => names.extend(aliases.iter().copied()),
                    TopAliases::No => {}
                }
            }
            (first, "mx ".to_string(), names)
        }
    };
    let suggestion = did_you_mean(token, &candidates)
        .map_or_else(String::new, |best| format!("\n\n  did you mean `{prefix}{best}`?"));
    Some(format!(
        "unknown help topic `{}`{suggestion}\n\n  run `mx help` for the command list",
        crate::util::display_safe(&full.join(" "), false)
    ))
}

/// The closest candidate to `token`, by edit distance, when it is plausibly
/// the word the user meant (distance at most 2, a prefix either way, or one
/// is a prefix of the other).
fn did_you_mean<'a>(token: &str, candidates: &[&'a str]) -> Option<&'a str> {
    let mut best: Option<(&'a str, usize)> = None;
    for &candidate in candidates {
        let distance = edit_distance(token, candidate);
        let plausible = distance <= 2
            || (token.len() >= 2 && candidate.starts_with(token))
            || token.starts_with(candidate);
        if plausible && best.is_none_or(|(_, d)| distance < d) {
            best = Some((candidate, distance));
        }
    }
    best.map(|(candidate, _)| candidate)
}

/// Levenshtein distance over characters.
fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.iter().enumerate() {
        let mut next = vec![i + 1];
        for (j, cb) in b.iter().enumerate() {
            next.push((next[j] + 1).min(row[j + 1] + 1).min(row[j] + usize::from(ca != cb)));
        }
        row = next;
    }
    row[b.len()]
}

/// `mx COMMAND --help` on an unknown path (CLI-02): the `--help`/`-h` sits
/// directly after one or two command words, and that path is not a command
/// mx knows. A flag at position 0 is the bare overview request, and past
/// two words it is payload text (`mx worker send NAME --help` is a
/// message), matching [`help_request`].
pub(crate) fn help_flag_error(args: &[String]) -> Option<String> {
    let flag = args.iter().position(|a| a == "--help" || a == "-h")?;
    if flag == 0 || flag > 2 {
        return None;
    }
    unknown_help_error(&command_path(&args[..flag]))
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
            "--self" | "--parent" => {
                if i + 1 >= tail.len() {
                    return Some(tail[i].clone());
                }
                i += 2;
            }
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
        _ => "",
    }
}

/// "mx COMMAND --help" is how an agent learns the real option list. Answering
/// with the generic index instead is what sent agents into mx's source tree.
/// "mx help COMMAND" is handled separately, at the top of `run()`.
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
    use super::{help_flag_error, unknown_help_error, HELP};

    /// The index is the only discovery surface before config loads. A command
    /// that dispatch answers but the index omits is invisible to an agent, so
    /// pin every primary command here.
    #[test]
    fn the_index_names_every_command() {
        for needle in [
            "mx init",
            "mx worker list",
            "mx tui",
            "mx dashboard",
            "mx history",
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
            "mx orchestrator-prompt",
            "mx orchestrator-skill",
            "mx models",
        ] {
            assert!(HELP.contains(needle), "HELP index lost `{needle}`");
        }
    }

    /// CLI-02: a bare prefix keeps the overview, a known path keeps its
    /// page, and an unknown path is an error with a suggestion.
    #[test]
    fn unknown_help_paths_are_errors_with_suggestions() {
        for known in [
            &[][..],
            &["worker"][..],
            &["worker", "spawn"][..],
            &["objective", "list"][..],
            &["lock", "acquire"][..],
            &["log"][..],
            &["spawn"][..],
            &["--help"][..],
        ] {
            assert!(
                unknown_help_error(known).is_none(),
                "`{known:?}` must stay a help page"
            );
        }
        let err = unknown_help_error(&["worker", "spwan"]).expect("a typo must be refused");
        assert!(err.contains("unknown help topic `worker spwan`"), "{err}");
        assert!(err.contains("did you mean `mx worker spawn`"), "{err}");
        let err = unknown_help_error(&["typo"]).expect("an unknown topic must be refused");
        assert!(err.contains("unknown help topic `typo`"), "{err}");
        assert!(err.contains("mx help"), "{err}");
        // `mx worker typo --help`: the flag right after the path.
        let args: Vec<String> = ["worker", "typo", "--help"]
            .iter()
            .map(std::string::ToString::to_string)
            .collect();
        assert!(help_flag_error(&args).is_some());
        // Payload position is not a help request.
        let args: Vec<String> = ["worker", "send", "name", "--help"]
            .iter()
            .map(std::string::ToString::to_string)
            .collect();
        assert!(help_flag_error(&args).is_none());
    }
}
