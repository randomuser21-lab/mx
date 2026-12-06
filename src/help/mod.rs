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

pub(crate) use commands::{
    BACK_HELP, CONFIG_HELP, DASHBOARD_HELP, DOCTOR_HELP, FEEDBACK_HELP, HISTORY_HELP, INIT_HELP,
    INSTALL_HELP, LOCK_HELP, MASTER_HELP, MCP_HELP, MODELS_HELP, OBJECTIVE_HELP,
    ORCHESTRATOR_PROMPT_HELP, ORCHESTRATOR_SKILL_HELP, PLUGINS_HELP, RESTORE_HELP,
};
use commands::LOG_HELP;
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
  mx worker restart NAME [--fresh] [--mx-tools ...]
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
  mx plugins list|validate|show   inspect the configured plugins
  mx mcp                     run the MCP server on stdio (used by harnesses)
  mx mcp install             prepare native MCP wiring for each harness
  mx models [HARNESS] [--json]  list the models a harness offers
  mx install claude|codex|prime|pi|omp|freepi|freebuff|fx|jcode|opencode|unharnessed
                                        install mx into the harness's own config
  mx restore                 recreate workers lost to a reboot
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
        ("plugins" | "plugin", _) => PLUGINS_HELP,
        ("restore", _) => RESTORE_HELP,
        ("models", _) => MODELS_HELP,
        ("mcp", _) => MCP_HELP,
        ("tui" | "dashboard", _) => DASHBOARD_HELP,
        ("master", _) => MASTER_HELP,
        ("back" | "home", _) => BACK_HELP,
        ("orchestrator-prompt" | "prompt", _) => ORCHESTRATOR_PROMPT_HELP,
        ("orchestrator-skill" | "supervision", _) => ORCHESTRATOR_SKILL_HELP,
        // Top-level alias for a worker subcommand: `mx <alias>`.
        _ => WORKER_SUBS
            .iter()
            .find(|w| match &w.top {
                TopAliases::No => false,
                TopAliases::Same => w.worker.contains(&first),
                TopAliases::Only(aliases) => aliases.contains(&first),
            })?
            .page,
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
    use super::{HELP, PLUGINS_HELP};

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
            "mx plugins",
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

    /// The manifest in [`PLUGINS_HELP`] is the contract an agent copies: a
    /// page that teaches a manifest the parser refuses is worse than no page.
    #[test]
    fn the_plugins_help_manifest_parses() {
        let start = PLUGINS_HELP
            .find("schema_version = 1")
            .expect("the example manifest has a schema_version line");
        let end = PLUGINS_HELP[start..]
            .find("\n\nKinds:")
            .map(|i| start + i)
            .unwrap_or(PLUGINS_HELP.len());
        let example = &PLUGINS_HELP[start..end];
        let plugin = crate::config::parse_plugin(example)
            .unwrap_or_else(|e| panic!("PLUGINS_HELP manifest refused: {e}\n{example}"));
        assert_eq!(plugin.name, "status-panel");
        assert_eq!(plugin.kind, crate::plugin::Kind::Panel);
        assert_eq!(plugin.requires, ["STATUS", "ARGV"]);
        assert_eq!(plugin.interval, 30);
        assert!(plugin.enabled);
        assert_eq!(
            plugin.hooks.status.as_deref(),
            Some(&["status-panel".to_string(), "--line".to_string()][..])
        );
    }
}