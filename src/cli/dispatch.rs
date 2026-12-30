//! The top-level verb router: global-option handling, the pre-config commands
//! that must survive a broken config, and the main dispatch after config load.

use super::globals::{extract_globals, strip_if_safe, Globals};
use super::resolve_root::resolve_root;
use crate::commands::{
    cmd_approve, cmd_back, cmd_broadcast, cmd_capture, cmd_children, cmd_config, cmd_deny,
    cmd_doctor, cmd_feedback, cmd_inbox, cmd_init, cmd_install, cmd_kill, cmd_list, cmd_log,
    cmd_messages, cmd_models, cmd_objective, cmd_open, cmd_prune, cmd_restart, cmd_restore,
    cmd_send, cmd_spawn, cmd_spawn_team, cmd_status, cmd_submit_result, cmd_wait, cmd_watch,
    print_config_header, print_config_repair_hint,
};
use crate::config::socket_for;
use crate::config::{self, Config};
use crate::dashboard::run_tui;
use crate::tmux::Tmux;
use crate::vocabulary::help::unimplemented_worker_hint;
use crate::vocabulary::help::{flag_page, page_for, ORCHESTRATOR_SKILL_HELP};
use crate::vocabulary::surface;
use crate::{log, skill, util};
use std::path::Path;

/// Refuse a tail on a command that takes no argument, with the same
/// `unexpected argument` wording the strict parsers (`objective show`,
/// `mx log`) already use, so a typo'd extra token is named instead of
/// silently ignored while the command runs as if it had not been typed.
fn reject_extra_args(tail: &[String], usage: &str) -> Result<(), String> {
    match tail.first() {
        Some(extra) => Err(format!(
            "unexpected argument `{}`\n\n  usage: {}",
            util::display_safe(extra, false),
            usage
        )),
        None => Ok(()),
    }
}

/// `mx help COMMAND`: the one implementation shared by the bare invocation
/// and the form after global options (`mx --root DIR help COMMAND`).
fn answer_help(path: &[String]) -> Result<i32, String> {
    // CLI-02: `mx help typo` is an error on stderr (exit 1 via main), not the
    // overview at exit 0. The bare prefix (`mx help`) and known paths keep
    // their page.
    print!("{}", page_for(path)?);
    Ok(0)
}

/// Whether a command only reads or closes workers, or lets one report. Such a
/// command must still answer when the project's folder was moved or deleted: its
/// workers keep running. Everything else starts a worker or writes into the folder.
fn needs_state_only(rest: &[String]) -> bool {
    match rest.first().map(String::as_str) {
        Some("doctor" | "log" | "logs" | "config") => true,
        Some("worker" | "workers") => rest.get(1).is_none_or(|sub| {
            sub.starts_with('-')
                || matches!(
                    surface::canonical_worker_sub(sub),
                    Some(
                        "list"
                            | "children"
                            | "open"
                            | "send"
                            | "capture"
                            | "inbox"
                            | "messages"
                            | "status"
                            | "submit-result"
                            | "wait"
                            | "watch"
                            | "deny"
                            | "kill"
                            | "prune"
                    )
                )
        }),
        _ => false,
    }
}

pub(crate) fn run(args: &[String]) -> Result<i32, String> {
    if args.first().is_some_and(|a| a == "help") {
        return answer_help(&args[1..]);
    }
    let Globals {
        root: root_arg,
        socket: socket_arg,
        mut rest,
    } = extract_globals(args)?;
    // Legacy verb spellings route through the one `worker` arm, so each verb
    // is parsed in exactly one place.
    if let Some(sub) = rest
        .first()
        .and_then(|c| surface::top_level_worker_alias(c))
    {
        let mut normalized = vec!["worker".to_string(), sub.to_string()];
        normalized.extend_from_slice(&rest[1..]);
        rest = normalized;
    }
    // Also answer after global options: the help page lists --version beside
    // --root and --socket, so `mx --root DIR --version` is not "unknown".
    if rest.first().is_some_and(|a| a == "--version" || a == "-V") {
        println!("mx {}", util::version());
        return Ok(0);
    }
    // `mx --docs` is the spelling the brief teaches; `mx docs` is the same
    // command with a topic argument. Both answer before anything loads.
    if rest.first().is_some_and(|a| a == "--docs") {
        return crate::docs::run(&rest[1..]);
    }
    if rest.first().is_some_and(|a| a == "help") {
        return answer_help(&rest[1..]);
    }
    let (root_arg, socket_arg, rest) = strip_if_safe(root_arg, socket_arg, rest);
    // Help is static text: answer before anything touches the filesystem.
    // CLI-02: `mx worker typo --help` is the unknown-path error, not a page.
    if let Some(page) = flag_page(&rest)? {
        print!("{page}");
        return Ok(0);
    }
    let root = resolve_root(root_arg.as_deref(), needs_state_only(&rest))?;
    // Every diagnostic below lands in the project's log. Done after
    // resolve_root so a bad root is not logged into the wrong project.
    log::init(&root);
    if let Some(code) = dispatch_before_config(&root, socket_arg.as_deref(), &rest)? {
        return Ok(code);
    }
    let cfg = Config::load(&root)?;
    dispatch_after_config(&root, &cfg, socket_arg, &rest)
}

/// Commands that answer even when the config is broken: they repair or
/// install the integration, read the diagnostics log, or print baked-in
/// guidance. `Ok(None)` means the verb needs a loaded config.
fn dispatch_before_config(
    root: &Path,
    socket_arg: Option<&str>,
    rest: &[String],
) -> Result<Option<i32>, String> {
    let Some(command) = rest.first() else {
        return Ok(None);
    };
    match command.as_str() {
        "doctor" => {
            // Strict tail: `mx doctor extra` used to run the probe and drop
            // the extra token, so a mistyped check looked done.
            reject_extra_args(&rest[1..], "mx doctor")?;
            Ok(Some(cmd_doctor(root, socket_arg.map(str::to_string))?))
        }
        "init" => {
            reject_extra_args(&rest[1..], "mx init")?;
            Ok(Some(cmd_init(root)?))
        }
        // The docs are compiled into the binary, so they answer in a project
        // with no config, no state directory and no checkout of this
        // repository: a worker only has mx, and mx carries the text.
        "docs" | "doc" => Ok(Some(crate::docs::run(&rest[1..])?)),
        // `mx config` answers for a config that will not load: it is the page a
        // reader opens to find out *which* file is broken, and the parse error
        // used to be the end of the command instead of its answer.
        "config" => {
            reject_extra_args(&rest[1..], "mx config")?;
            let cfg = match Config::load(root) {
                Ok(cfg) => cfg,
                Err(e) => {
                    // The paths are the answer to "which file do I fix", so they
                    // print even when the parse fails; the parse error itself
                    // stays the one sanitized stderr line every command emits.
                    print_config_header(root);
                    println!();
                    print_config_repair_hint(root);
                    return Err(e);
                }
            };
            Ok(Some(cmd_config(root, &cfg)))
        }
        // The log is what you read when the config is the broken thing, so it
        // must answer before Config::load can fail.
        "log" | "logs" => Ok(Some(cmd_log(root, &rest[1..])?)),
        // The feedback box is the one human channel: a report about a broken
        // project must go out even when that project's config is the thing
        // that is broken, so it answers before Config::load like the log does.
        "feedback" | "feedbacks" => Ok(Some(cmd_feedback(root, &rest[1..])?)),
        "install" => Ok(Some(cmd_install(root, &rest[1..])?)),
        // The playbook is baked into the binary, not read from the project:
        // a broken config must not hide the guidance, and every harness
        // reaches the same text through the same command.
        "orchestrator-skill" | "supervision" => {
            let tail = &rest[1..];
            // Strict tail: the only accepted token is a single `--checklist`;
            // a positional used to be ignored while the playbook printed as
            // if the invocation were clean.
            let mut checklist = false;
            for arg in tail {
                if arg == "--checklist" && !checklist {
                    checklist = true;
                } else if arg == "--checklist" || !arg.starts_with('-') {
                    return Err(format!(
                        "unexpected argument `{}`\n\n  usage: mx orchestrator-skill [--checklist]",
                        util::display_safe(arg, false)
                    ));
                } else {
                    return Err(format!(
                        "unknown option `{}`\n\n{ORCHESTRATOR_SKILL_HELP}",
                        util::display_safe(arg, false)
                    ));
                }
            }
            let text = if checklist {
                skill::checklist()
            } else {
                skill::playbook()
            };
            print!("{text}");
            Ok(Some(0))
        }
        _ => Ok(None),
    }
}

/// The main verb table, reached only after the config loads.
fn dispatch_after_config(
    root: &Path,
    cfg: &Config,
    socket_arg: Option<String>,
    rest: &[String],
) -> Result<i32, String> {
    let socket = socket_for(cfg, root, socket_arg);
    let tmux = Tmux::new(&socket);
    let Some(command) = rest.first() else {
        return run_tui(root, cfg, &tmux);
    };
    let command = command.as_str();
    let tail = &rest[1..];
    match command {
        "tui" | "dashboard" => {
            reject_extra_args(tail, "mx tui")?;
            run_tui(root, cfg, &tmux)
        }
        "restore" => {
            reject_extra_args(tail, "mx restore")?;
            cmd_restore(root, cfg)
        }
        "models" => cmd_models(root, cfg, tail),
        // The objective document is shared state behind plain CLI verbs.
        // There is no gate: the orchestrator and every worker share it.
        "objective" | "objectives" => cmd_objective(root, tail),
        "worker" | "workers" => {
            // Help was already answered above: mx worker --help prints the
            // worker overview and mx worker spawn --help prints that
            // command's own options.
            let Some(sub) = tail.first() else {
                return cmd_list(root, cfg, &[]);
            };
            // `mx worker --json` is the bare form with a flag: the index
            // promises `mx worker` is `mx worker list`, and a leading option
            // carries no subcommand word to resolve, so it belongs to `list`.
            if sub.starts_with('-') {
                return cmd_list(root, cfg, tail);
            }
            let sub_args = &tail[1..];
            // Canonicalise the spelling: every alias runs the same verb.
            let canonical = surface::canonical_worker_sub(sub);
            match canonical {
                Some("list") => cmd_list(root, cfg, sub_args),
                Some("children") => cmd_children(root, cfg, sub_args),
                Some("spawn") => cmd_spawn(root, cfg, &tmux, sub_args),
                Some("spawn-team") => cmd_spawn_team(root, cfg, &tmux, sub_args),
                Some("approve") => cmd_approve(root, cfg, &tmux, sub_args),
                Some("deny") => cmd_deny(root, sub_args),
                Some("open") => cmd_open(root, &tmux, sub_args),
                Some("send") => cmd_send(root, sub_args),
                Some("capture") => cmd_capture(root, &tmux, sub_args),
                Some("inbox") => cmd_inbox(root, sub_args),
                Some("messages") => cmd_messages(root, sub_args),
                Some("broadcast") => cmd_broadcast(root, sub_args),
                Some("status") => cmd_status(root, sub_args),
                Some("submit-result") => cmd_submit_result(root, sub_args),
                Some("restart") => cmd_restart(root, cfg, sub_args),
                Some("wait") => cmd_wait(root, sub_args),
                Some("watch") => cmd_watch(root, cfg, sub_args),
                Some("kill") => cmd_kill(root, &tmux, sub_args),
                Some("prune") => cmd_prune(root, sub_args),
                // Legacy top-level spellings were canonicalised above; the
                // only way here is a spelling this table does not know.
                _ => {
                    let suggestion = util::did_you_mean(sub, &surface::group_spellings("worker"))
                        .map_or_else(String::new, |best| {
                            format!("\n\n  did you mean `mx worker {best}`?")
                        });
                    let verbs = surface::canonical_worker_verbs().join("|");
                    Err(format!(
                        "unknown worker subcommand `{}`{suggestion}{}\n\n  mx worker {verbs}\n  mx worker --help shows every subcommand\n",
                        util::display_safe(sub, false),
                        unimplemented_worker_hint(sub)
                    ))
                }
            }
        }
        // `mx back` is navigation, not a worker verb; worker aliases never
        // rewrite it into the `worker` arm.
        "back" | "home" => {
            // `mx back` attaches the caller to the orchestrator session, so a
            // worker that runs it takes over the orchestrator's terminal. There
            // is no capability gate in front of it: the `--mx-tools` barrier
            // that once held a `navigate` permission is gone, and this verb has
            // no other guard.
            cmd_back(cfg, &tmux, tail)
        }
        "orchestrator-prompt" | "prompt" => {
            reject_extra_args(tail, "mx orchestrator-prompt")?;
            print!("{}", config::orchestrator_instructions());
            Ok(0)
        }
        other => {
            // An external `mx-<verb>` on PATH is the last extension point.
            if let Some(bin) = util::which(&format!("mx-{other}")) {
                // The globals were consumed above, so hand them over through
                // the variables mx itself reads: the tail stays the command's.
                let status = std::process::Command::new(bin)
                    .args(tail)
                    .env("MX_PROJECT", root)
                    .env("MX_TMUX_SOCKET", &socket)
                    .status()
                    .map_err(|e| {
                        format!(
                            "could not run `mx-{}`: {}",
                            util::display_safe(other, false),
                            util::display_safe(&e.to_string(), false)
                        )
                    })?;
                return Ok(status.code().unwrap_or(1));
            }
            let suggestion = util::did_you_mean(other, &surface::top_level_spellings())
                .map_or_else(String::new, |best| {
                    format!("\n\n  did you mean `mx {best}`?")
                });
            Err(format!(
                "unknown command `{}`{suggestion}\n\n  run `mx help` for the command list",
                util::display_safe(other, false)
            ))
        }
    }
}
