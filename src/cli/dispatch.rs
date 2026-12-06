//! The top-level verb router: global-option handling, the pre-config commands
//! that must survive a broken config, and the main dispatch after config load.

use super::globals::{extract_globals, Globals, SAFE_COMMANDS, SAFE_WORKER_SUBCOMMANDS};
use super::plugin_cli::plugin_cli;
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
    command_help, command_path, help_request, unimplemented_worker_hint, unknown_mcp_arg, HELP,
    MCP_HELP, ORCHESTRATOR_SKILL_HELP,
};
use crate::tmux::Tmux;
use crate::{log, master, mcp, plugin, skill, util};

pub fn run(args: Vec<String>) -> Result<i32, String> {
    if args.is_empty() {
        let root = resolve_root(None)?;
        log::init(&root);
        let cfg = Config::load(&root)?;
        let socket = socket_for(&cfg, &root, None);
        return run_tui(root, cfg, Tmux::new(&socket));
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
    let Globals {
        root: mut root_arg,
        socket: mut socket_arg,
        mut rest,
    } = extract_globals(&args)?;
    // Also answer after the global options, the way --help does: the help
    // page lists --version beside --root and --socket, and a user typing
    // `mx --root DIR --version` should not get "unknown command".
    if rest.first().is_some_and(|a| a == "--version" || a == "-V") {
        println!("mx {}", util::version());
        return Ok(0);
    }
    // `mx --root DIR help [COMMAND]` is the help page, not a verb: the
    // catch-all below would read `help` as a plugin or an external command.
    if rest.first().is_some_and(|a| a == "help") {
        let page = command_help(&command_path(&rest[1..])).unwrap_or_else(|| HELP.to_string());
        print!("{}", page);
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
            "init" => {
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
            // `plugins validate` and the bare usage form read no config: answer
            // before Config::load, or the manifest that breaks the load is the
            // one it cannot validate.
            "plugins" | "plugin"
                if !matches!(rest.get(1).map(String::as_str), Some("list" | "show")) =>
            {
                enforce_worker_policy(&root, "plugins", &rest[1..])?;
                return plugin_cli(&root, &rest[1..]);
            }
            // The playbook is baked into the binary, not read from the project:
            // a broken config must not hide the guidance, and every harness
            // reaches the same text through the same command.
            "orchestrator-skill" | "supervision" => {
                let tail = &rest[1..];
                if let Some(flag) = tail.iter().find(|a| a.starts_with('-')) {
                    if flag.as_str() != "--checklist" {
                        return Err(format!(
                            "unknown option `{}`\n\n{}",
                            flag, ORCHESTRATOR_SKILL_HELP
                        ));
                    }
                }
                let text = if tail.iter().any(|a| a == "--checklist") {
                    skill::checklist()
                } else {
                    skill::playbook()
                };
                print!("{}", text);
                return Ok(0);
            }
            _ => {}
        }
    }
    let cfg = Config::load(&root)?;
    let socket = socket_for(&cfg, &root, socket_arg);
    let tmux = Tmux::new(&socket);
    let Some(command) = rest.first() else {
        return run_tui(root, cfg, tmux);
    };
    let command = command.as_str();
    let tail = &rest[1..];
    match command {
        "tui" | "dashboard" => run_tui(root, cfg, tmux),
        "restore" => {
            enforce_worker_policy(&root, "restore", tail)?;
            cmd_restore(&root, &cfg)
        }
        "config" => cmd_config(&root, &cfg),
        "plugins" | "plugin" => {
            enforce_worker_policy(&root, "plugins", tail)?;
            plugin_cli(&root, tail)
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
        // Legacy spellings kept so existing scripts keep working.
        // The policy gate applies here too: routing them straight to the
        // cmd_* functions let a restricted worker bypass `mx worker ...`
        // by writing `mx list`, `mx kill` and friends.
        "list" | "ls" => {
            enforce_worker_policy(&root, "list", tail)?;
            cmd_list(&root, &cfg, tail)
        }
        "spawn" | "new" => cmd_spawn(&root, &cfg, &tmux, tail),
        "open" | "attach" | "go" => {
            enforce_worker_policy(&root, "open", tail)?;
            cmd_open(&root, &tmux, tail)
        }
        "send" => {
            enforce_worker_policy(&root, "send", tail)?;
            cmd_send(&root, tail)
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
            cmd_send(&root, tail)
        }
        "wait" => {
            enforce_worker_policy(&root, "wait", tail)?;
            cmd_wait(&root, tail)
        }
        "status" => {
            enforce_worker_policy(&root, "status", tail)?;
            cmd_status(&root, tail)
        }
        "restart" => {
            enforce_worker_policy(&root, "restart", tail)?;
            cmd_restart(&root, &cfg, tail)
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
                enforce_worker_policy(&root, "install", &[])?;
                // A harness whose binary is not on PATH is reported `missing` and
                // never wired: the plugin-aware setup already refused to run its
                // hooks (that would write a user-level file for a harness that
                // cannot run), so `ready` below means real wiring.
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
        other => {
            // A configured plugin that adds a verb runs here, with the tail
            // passed through untouched: the plugin owns its own argv. A
            // disabled plugin is inert, so it must not answer either.
            if let Some(found) = cfg
                .plugins
                .plugins
                .iter()
                .find(|p| p.enabled && p.name == other)
            {
                let runs = found.kind == plugin::Kind::Cli
                    || (found.kind == plugin::Kind::Hook && !found.command.is_empty());
                if runs {
                    let mut command = std::process::Command::new(&found.command[0]);
                    command.args(found.command[1..].iter()).args(tail);
                    return command
                        .status()
                        .map(|status| status.code().unwrap_or(1))
                        .map_err(|e| {
                            format!(
                                "could not run plugin `{}`: {}",
                                util::display_safe(other, false),
                                util::display_safe(&e.to_string(), false)
                            )
                        });
                }
            }
            // Second barrier: loading already refuses a plugin named after a
            // core verb, so this only fires for a registry built another way.
            if plugin::PROTECTED_VERBS.contains(&other) {
                return Err(format!(
                    "verb `{}` is part of the core",
                    util::display_safe(other, false)
                ));
            }
            // An external `mx-<verb>` on PATH is the last extension point.
            if let Some(bin) = util::which(&format!("mx-{}", other)) {
                let status = std::process::Command::new(bin).args(tail).status().map_err(|e| {
                    format!(
                        "could not run `mx-{}`: {}",
                        util::display_safe(other, false),
                        util::display_safe(&e.to_string(), false)
                    )
                })?;
                return Ok(status.code().unwrap_or(1));
            }
            let mut message = format!(
                "unknown command `{}`\n\n{}",
                util::display_safe(other, false),
                HELP
            );
            // Only plugins dispatch can actually run: a panel/tool/harness or
            // a command-less hook is not a verb, so naming it is a dead end.
            let configured: Vec<&str> = cfg
                .plugins
                .plugins
                .iter()
                .filter(|p| {
                    p.enabled
                        && (p.kind == plugin::Kind::Cli
                            || (p.kind == plugin::Kind::Hook && !p.command.is_empty()))
                })
                .map(|p| p.name.as_str())
                .collect();
            if !configured.is_empty() {
                message.push_str(&format!("\n(configured plugins: {})", configured.join(", ")));
            }
            Err(message)
        }
    }
}