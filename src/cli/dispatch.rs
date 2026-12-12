//! The top-level verb router: global-option handling, the pre-config commands
//! that must survive a broken config, and the main dispatch after config load.

use super::globals::{extract_globals, strip_if_safe, Globals};
use super::resolve_root::resolve_root;
use super::socket::socket_for;
use super::surface;
use crate::commands::{
    cmd_approve, cmd_back, cmd_broadcast, cmd_capture, cmd_children, cmd_config, cmd_deny,
    cmd_doctor, cmd_feedback, cmd_history, cmd_inbox, cmd_init, cmd_install, cmd_kill, cmd_list,
    cmd_lock, cmd_log, cmd_mcp_install, cmd_messages, cmd_models, cmd_objective, cmd_open,
    cmd_prune, cmd_restart, cmd_restore, cmd_send, cmd_spawn, cmd_spawn_team, cmd_status,
    cmd_submit_result, cmd_wait, enforce_objective_policy, enforce_worker_policy,
};
use crate::config::{self, Config};
use crate::dashboard::run_tui;
use crate::help::{flag_page, page_for, MCP_HELP, ORCHESTRATOR_SKILL_HELP};
use crate::tmux::Tmux;
use crate::{log, master, mcp, skill, util};
use std::path::{Path, PathBuf};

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

/// `mx mcp` consumes only `--self NAME` and `--parent NAME`; anything else is a
/// typo, and starting a stdio server for `mx mcp installl` would look like a
/// success while doing nothing.
fn unknown_mcp_arg(tail: &[String]) -> Option<String> {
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
    // is parsed and policy-gated in exactly one place.
    if let Some(sub) = rest.first().and_then(|c| surface::top_level_worker_alias(c)) {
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
    let root = resolve_root(root_arg.as_deref())?;
    // Every diagnostic below lands in the project's log. Done after
    // resolve_root so a bad root is not logged into the wrong project.
    log::init(&root);
    if let Some(code) = dispatch_before_config(&root, &socket_arg, &rest)? {
        return Ok(code);
    }
    let cfg = Config::load(&root)?;
    dispatch_after_config(root, cfg, socket_arg, &rest)
}

/// Commands that answer even when the config is broken: they repair or
/// install the integration, read the audit trail, print baked-in guidance, or
/// browse the global store. `Ok(None)` means the verb needs a loaded config.
fn dispatch_before_config(
    root: &Path,
    socket_arg: &Option<String>,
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
            Ok(Some(cmd_doctor(root, socket_arg.clone())?))
        }
        "init" => {
            reject_extra_args(&rest[1..], "mx init")?;
            enforce_worker_policy(root, "init", &[])?;
            Ok(Some(cmd_init(root)?))
        }
        // The log is what you read when the config is the broken thing, so it
        // must answer before Config::load can fail.
        "log" | "logs" => Ok(Some(cmd_log(root, &rest[1..])?)),
        // Global audit trail; needs no project state, so it answers before
        // Config::load like the log does.
        "history" => Ok(Some(cmd_history(&rest[1..])?)),
        // Cross-project browser over the global store: needs no project
        // config, so it answers before Config::load like history does. Gated
        // like any worker verb: a restricted worker must not read the whole
        // machine or attach to a foreign session through it.
        "master" => {
            enforce_worker_policy(root, "master", &rest[1..])?;
            // Strict tail: `master` takes options only, so a positional token is
            // a usage mistake. `master::run` names an unknown *option* itself
            // but ignores a bare word, which used to fall through to the
            // interactive screen as if the invocation had been clean.
            if let Some(extra) = rest[1..].iter().find(|a| !a.starts_with('-')) {
                return Err(format!(
                    "unexpected argument `{}`\n\n  usage: mx master [--list] [--json]",
                    util::display_safe(extra, false)
                ));
            }
            Ok(Some(master::run(&rest[1..])?))
        }
        "install" => {
            enforce_worker_policy(root, "install", &[])?;
            Ok(Some(cmd_install(root, &rest[1..])?))
        }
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
    root: PathBuf,
    cfg: Config,
    socket_arg: Option<String>,
    rest: &[String],
) -> Result<i32, String> {
    let socket = socket_for(&cfg, &root, socket_arg);
    let tmux = Tmux::new(&socket);
    let Some(command) = rest.first() else {
        return run_tui(&root, &cfg, &tmux);
    };
    let command = command.as_str();
    let tail = &rest[1..];
    match command {
        "tui" | "dashboard" => {
            reject_extra_args(tail, "mx tui")?;
            run_tui(&root, &cfg, &tmux)
        }
        "restore" => {
            reject_extra_args(tail, "mx restore")?;
            enforce_worker_policy(&root, "restore", tail)?;
            cmd_restore(&root, &cfg)
        }
        "config" => {
            reject_extra_args(tail, "mx config")?;
            Ok(cmd_config(&root, &cfg))
        }
        "models" => cmd_models(&cfg, tail),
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
        // Coordination, not a worker tool: a restricted worker may still take
        // a lock, because the lock is what keeps two workers from colliding.
        "lock" => cmd_lock(&root, tail),
        "worker" | "workers" => {
            // Help was already answered above: mx worker --help prints the
            // worker overview and mx worker spawn --help prints that
            // command's own options.
            let Some(sub) = tail.first() else {
                enforce_worker_policy(&root, "list", &[])?;
                return cmd_list(&root, &cfg, &[]);
            };
            let sub_args = &tail[1..];
            // Validate the spelling before the policy gate: a typo used to be
            // refused as "not part of the mx tool surface", which reads as a
            // missing capability instead of a misspelled verb.
            let canonical = surface::canonical_worker_sub(sub);
            // Only a known verb reaches the gate: a typo must read as a typo,
            // not as "this worker may not use that capability".
            if canonical.is_some() {
                enforce_worker_policy(&root, sub, sub_args)?;
            }
            match canonical {
                Some("list") => cmd_list(&root, &cfg, sub_args),
                Some("children") => cmd_children(&root, &cfg, sub_args),
                Some("spawn") => cmd_spawn(&root, &cfg, &tmux, sub_args),
                Some("spawn-team") => cmd_spawn_team(&root, &cfg, &tmux, sub_args),
                Some("approve") => cmd_approve(&root, &cfg, &tmux, sub_args),
                Some("deny") => cmd_deny(&root, sub_args),
                Some("open") => cmd_open(&root, &tmux, sub_args),
                Some("send") => cmd_send(&root, sub_args),
                Some("capture") => cmd_capture(&root, &tmux, sub_args),
                Some("inbox") => cmd_inbox(&root, sub_args),
                Some("messages") => cmd_messages(&root, sub_args),
                Some("broadcast") => cmd_broadcast(&root, sub_args),
                Some("status") => cmd_status(&root, sub_args),
                Some("submit-result") => cmd_submit_result(&root, sub_args),
                Some("restart") => cmd_restart(&root, &cfg, sub_args),
                Some("wait") => cmd_wait(&root, sub_args),
                Some("kill") => cmd_kill(&root, &tmux, sub_args),
                Some("prune") => cmd_prune(&root, &tmux, sub_args),
                // Legacy top-level spellings were canonicalised above; the
                // only way here is a spelling this table does not know.
                _ => {
                    let suggestion =
                        util::did_you_mean(sub, &surface::group_spellings("worker")).map_or_else(
                            String::new,
                            |best| format!("\n\n  did you mean `mx worker {best}`?"),
                        );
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
            // `mx back` attaches the caller to the orchestrator session. A
            // worker that can call it can take over the orchestrator's
            // terminal, so it is gated as the `navigate` capability.
            enforce_worker_policy(&root, "back", tail)?;
            cmd_back(&cfg, &tmux, tail)
        }
        "mcp" => {
            if tail.first().is_some_and(|c| c == "install") {
                if tail.len() != 1 {
                    return Err("mx mcp install takes no arguments".to_string());
                }
                enforce_worker_policy(&root, "install", &[])?;
                // A harness whose binary is not on PATH is reported `missing`
                // and never wired (that would write a user-level file for a
                // harness that cannot run), so `ready` below means real wiring.
                return cmd_mcp_install(&root, &cfg);
            } else if let Some(other) = unknown_mcp_arg(tail) {
                // `mx mcp` with no argument is the stdio server, but a typo
                // like `mx mcp installl` must not look like a success.
                Err(format!(
                    "unknown mcp subcommand `{}`\n\n{}",
                    util::display_safe(&other, false),
                    MCP_HELP
                ))
            } else {
                // Codex does not pass the worker environment to MCP children,
                // so the spawn site states the parent explicitly. Either
                // way `--parent` is only the claimed parent: `Server`
                // keeps it as a cross-check and `message_parent` targets
                // the caller's record parent (T2), so a forged flag is
                // rejected by name at send time rather than obeyed — and
                // rather than dropped when no `--self` accompanies it.
                let opt = |flag: &str| {
                    tail.iter()
                        .position(|a| a == flag)
                        .and_then(|i| tail.get(i + 1))
                        .cloned()
                };
                let mut server = match opt("--self") {
                    Some(self_name) => mcp::Server::with_identity(
                        root,
                        cfg,
                        tmux,
                        &self_name,
                        opt("--parent").unwrap_or_default(),
                    )?,
                    None => match opt("--parent") {
                        Some(claimed_parent) => {
                            mcp::Server::new_with_claimed_parent(root, cfg, tmux, claimed_parent)
                        }
                        None => mcp::Server::new(root, cfg, tmux),
                    },
                };
                server.run()?;
                Ok(0)
            }
        }
        "orchestrator-prompt" | "prompt" => {
            reject_extra_args(tail, "mx orchestrator-prompt")?;
            print!("{}", config::orchestrator_instructions());
            Ok(0)
        }
        other => {
            // An external `mx-<verb>` on PATH is the last extension point.
            if let Some(bin) = util::which(&format!("mx-{other}")) {
                let status = std::process::Command::new(bin)
                    .args(tail)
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
