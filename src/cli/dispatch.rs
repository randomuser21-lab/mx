//! The top-level verb router: global-option handling, the pre-config commands
//! that must survive a broken config, and the main dispatch after config load.

use super::globals::{
    extract_globals, strip_root_socket, Globals, SAFE_COMMANDS, SAFE_WORKER_SUBCOMMANDS,
};
use super::resolve_root::resolve_root;
use super::socket::socket_for;
use crate::commands::{
    cmd_approve, cmd_back, cmd_broadcast, cmd_capture, cmd_children, cmd_config, cmd_deny,
    cmd_doctor, cmd_feedback, cmd_history, cmd_inbox, cmd_init, cmd_install, cmd_kill, cmd_list,
    cmd_lock, cmd_log, cmd_mcp_install, cmd_messages, cmd_models, cmd_objective, cmd_open,
    cmd_prune, cmd_restart, cmd_restore, cmd_send, cmd_spawn, cmd_spawn_team, cmd_status,
    cmd_submit_result, cmd_wait, enforce_objective_policy, enforce_worker_policy,
};
use crate::config::{self, Config};
use crate::dashboard::run_tui;
use crate::help::{
    command_help, command_path, help_flag_error, help_request, unimplemented_worker_hint,
    unknown_help_error, unknown_mcp_arg, HELP, MCP_HELP, ORCHESTRATOR_SKILL_HELP,
};
use crate::tmux::Tmux;
use crate::{log, master, mcp, skill, util};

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

pub(crate) fn run(args: &[String]) -> Result<i32, String> {
    if args.is_empty() {
        let root = resolve_root(None)?;
        log::init(&root);
        let cfg = Config::load(&root)?;
        let socket = socket_for(&cfg, &root, None);
        return run_tui(&root, &cfg, &Tmux::new(&socket));
    }
    if matches!(args[0].as_str(), "-h" | "--help") {
        println!("{HELP}");
        return Ok(0);
    }
    // "mx help COMMAND" prints the same page a command prints for its own
    // --help; without a known command it falls back to the overview.
    if args[0] == "help" {
        // CLI-02: `mx help typo` is an error on stderr (exit 1 via main),
        // not the overview at exit 0. The bare prefix (`mx help`) and known
        // paths keep their page.
        let path = command_path(&args[1..]);
        if let Some(err) = unknown_help_error(&path) {
            return Err(err);
        }
        let page = command_help(&path).unwrap_or_else(|| HELP.to_string());
        print!("{page}");
        return Ok(0);
    }
    if args[0] == "--version" || args[0] == "-V" {
        // Falls back to the Cargo version when the build had no git checkout.
        println!("mx {}", util::version());
        return Ok(0);
    }
    let Globals {
        root: mut root_arg,
        socket: mut socket_arg,
        mut rest,
    } = extract_globals(args)?;
    // Legacy top-level spellings of worker subcommands (`mx kill`, `mx read`,
    // ...) route through the one `worker` dispatch arm, so each verb is
    // parsed and policy-gated in exactly one place instead of twice. `mx back`
    // is navigation, not a worker subcommand, and keeps its own arm.
    if let Some(sub) = rest.first().and_then(|c| worker_alias(c)) {
        let mut normalized = vec!["worker".to_string(), sub.to_string()];
        normalized.extend_from_slice(&rest[1..]);
        rest = normalized;
    }
    // Also answer after the global options, the way --help does: the help
    // page lists --version beside --root and --socket, and a user typing
    // `mx --root DIR --version` should not get "unknown command".
    if rest.first().is_some_and(|a| a == "--version" || a == "-V") {
        println!("mx {}", util::version());
        return Ok(0);
    }
    // `mx --root DIR help [COMMAND]` is the help page, not a verb: the
    // catch-all below would read `help` as an external command.
    if rest.first().is_some_and(|a| a == "help") {
        let path = command_path(&rest[1..]);
        if let Some(err) = unknown_help_error(&path) {
            return Err(err);
        }
        let page = command_help(&path).unwrap_or_else(|| HELP.to_string());
        print!("{page}");
        return Ok(0);
    }
    // After the command, still honour --root/--socket for subcommands that do
    // not take free text. For send/spawn, the tail may legitimately contain
    // these words, so it stays untouched.
    if let Some(command) = rest.first().cloned() {
        let safe = SAFE_COMMANDS.contains(&command.as_str())
            || (command == "worker"
                && rest
                    .get(1)
                    .is_some_and(|s| SAFE_WORKER_SUBCOMMANDS.contains(&s.as_str())));
        if safe {
            let (found_root, found_socket, kept) = strip_root_socket(&rest);
            if let Some(value) = found_root {
                root_arg = Some(value);
            }
            if let Some(value) = found_socket {
                socket_arg = Some(value);
            }
            rest = kept;
        }
    }
    // Help is static text, so answer it before anything touches the
    // filesystem: a broken config or a missing directory must not hide the
    // documentation an agent is asking for.
    // CLI-02: `mx worker typo --help` must not fall back to a general page
    // at exit 0; it is the same unknown-path error as `mx help typo`.
    if let Some(err) = help_flag_error(&rest) {
        return Err(err);
    }
    if let Some(page) = help_request(&rest) {
        print!("{page}");
        return Ok(0);
    }
    let root = resolve_root(root_arg.as_deref())?;
    // Every diagnostic below - a failed command, a warning, a dashboard
    // action that did not stick - lands in the project's log. Done here
    // because the path needs the resolved root, and after resolve_root so a
    // bad root is not logged into the wrong project.
    log::init(&root);
    if rest.first().is_some_and(|c| c == "doctor") {
        // Strict tail: `mx doctor extra` used to run the probe and drop
        // the extra token, so a mistyped check looked done.
        reject_extra_args(&rest[1..], "mx doctor")?;
        return cmd_doctor(&root, socket_arg);
    }
    // These commands must work even when the config is broken: they are how a
    // user repairs or installs the integration, and how they read about
    // isolation profiles while a profile is broken.
    if let Some(command) = rest.first() {
        match command.as_str() {
            "init" => {
                reject_extra_args(&rest[1..], "mx init")?;
                enforce_worker_policy(&root, "init", &[])?;
                return cmd_init(&root);
            }
            // The log is what you read when the config is the broken thing,
            // so it must answer before Config::load can fail.
            "log" | "logs" => return cmd_log(&root, &rest[1..]),
            // Global audit trail; needs no project state, so it answers before
            // Config::load like the log does.
            "history" => return cmd_history(&rest[1..]),
            // Cross-project browser over the global store: needs no project
            // config, so it answers before Config::load like history does.
            // Gated like any worker verb: a restricted worker must not read the
            // whole machine or attach to a foreign session through it.
            "master" => {
                enforce_worker_policy(&root, "master", &rest[1..])?;
                return master::run(&rest[1..]);
            }
            "install" => {
                enforce_worker_policy(&root, "install", &[])?;
                return cmd_install(&root, &rest[1..]);
            }
            // The playbook is baked into the binary, not read from the project:
            // a broken config must not hide the guidance, and every harness
            // reaches the same text through the same command.
            "orchestrator-skill" | "supervision" => {
                let tail = &rest[1..];
                // Strict tail: the only accepted token is a single
                // `--checklist`; a positional used to be ignored while
                // the playbook printed as if the invocation were clean.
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
                return Ok(0);
            }
            _ => {}
        }
    }
    let cfg = Config::load(&root)?;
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
            enforce_worker_policy(&root, sub, sub_args)?;
            match sub.as_str() {
                "list" | "ls" => cmd_list(&root, &cfg, sub_args),
                "children" => cmd_children(&root, &cfg, sub_args),
                "spawn" | "new" | "start" => cmd_spawn(&root, &cfg, &tmux, sub_args),
                "spawn-team" | "spawn_team" | "team" => {
                    cmd_spawn_team(&root, &cfg, &tmux, sub_args)
                }
                "approve" => cmd_approve(&root, &cfg, &tmux, sub_args),
                "deny" => cmd_deny(&root, sub_args),
                "open" | "attach" | "go" => cmd_open(&root, &tmux, sub_args),
                "send" | "message" => cmd_send(&root, sub_args),
                "capture" | "tail" | "read" => cmd_capture(&root, &tmux, sub_args),
                "inbox" => cmd_inbox(&root, sub_args),
                "messages" => cmd_messages(&root, sub_args),
                "broadcast" => cmd_broadcast(&root, sub_args),
                "status" => cmd_status(&root, sub_args),
                "submit-result" | "submit_result" | "submit" => {
                    cmd_submit_result(&root, sub_args)
                }
                "restart" => cmd_restart(&root, &cfg, sub_args),
                "wait" => cmd_wait(&root, sub_args),
                "kill" | "rm" | "delete" => cmd_kill(&root, &tmux, sub_args),
                "prune" => cmd_prune(&root, &tmux, sub_args),
                other => Err(format!(
                    "unknown worker subcommand `{}`{}\n\n  mx worker list|children|spawn|spawn-team|approve|deny|open|send|capture|inbox|messages|broadcast|status|submit-result|wait|restart|kill|prune\n  mx worker --help shows every subcommand\n",
                    util::display_safe(other, false),
                    unimplemented_worker_hint(other)
                )),
            }
        }
        // Legacy top-level spellings were canonicalized to `mx worker <sub>`
        // above, so every worker verb — alias or not — is gated and dispatched
        // by the single arm above. `mx back` is navigation, not a worker verb.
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
                if tail.len() != 1 {
                    return Err("mx mcp install takes no arguments".to_string());
                }
                enforce_worker_policy(&root, "install", &[])?;
                // A harness whose binary is not on PATH is reported `missing` and
                // never wired (that would write a user-level file for a harness
                // that cannot run), so `ready` below means real wiring.
                cmd_mcp_install(&root, &cfg)?;
                Ok(0)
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
            Err(format!(
                "unknown command `{}`\n\n{}",
                util::display_safe(other, false),
                HELP
            ))
        }
    }
}

/// The canonical `mx worker` subcommand a legacy top-level spelling names, or
/// `None` when the command is not a worker verb.
///
/// The map is the whole legacy surface: `mx list|ls`, `mx spawn|new`,
/// `mx open|attach|go`, `mx send|message`, `mx capture|tail|read`, `mx wait`,
/// `mx status`, `mx restart`, `mx kill|rm|delete`. `mx worker ls` and friends
/// still accept their own aliases inside the worker arm; only the top-level
/// forms are rewritten here.
fn worker_alias(command: &str) -> Option<&'static str> {
    match command {
        "list" | "ls" => Some("list"),
        "spawn" | "new" => Some("spawn"),
        "open" | "attach" | "go" => Some("open"),
        "send" | "message" => Some("send"),
        "capture" | "tail" | "read" => Some("capture"),
        "wait" => Some("wait"),
        "status" => Some("status"),
        "restart" => Some("restart"),
        "kill" | "rm" | "delete" => Some("kill"),
        _ => None,
    }
}
