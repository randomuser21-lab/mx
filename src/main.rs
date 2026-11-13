mod config;
mod inbox;
mod mcp;
mod mcpconfig;
mod policy;
mod prime;
mod registry;
mod sandbox;
mod term;
mod tmux;
mod tui;
mod util;
mod worker;

use crate::config::Config;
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
                    [--sandbox PROFILE] [--mx-tools all|parent-only|LIST]
  mx worker open NAME       jump into a worker session
  mx worker send NAME TEXT  send a prompt to a worker
  mx worker capture NAME    read a worker terminal
  mx worker inbox [NAME] [--all] [--json] [--since CURSOR] [--reset]
                             read what workers wrote to their OUTBOX.jsonl
  mx worker status NAME STATE  running|waiting|done|error|paused|killed
  mx worker status done     (from a worker: uses MX_AGENT)
  mx worker wait [NAME...]  wait for workers to finish
  mx worker restart NAME [--fresh] [--sandbox P|none] [--mx-tools ...]
                             restart; OMP resumes unless --fresh
  mx worker kill NAME [--forget]  close it; --forget deletes the record
  mx back                    return to the orchestrator session
  mx doctor                  check tmux, harness commands and config
  mx mcp                     run the MCP server on stdio (used by harnesses)
  mx mcp install             prepare native MCP wiring for each harness
  mx install claude|codex|prime|pi|omp  install mx into the harness's own config
  mx restore                 recreate workers lost to a reboot
  mx orchestrator-prompt     print notes meant for the orchestrator

Global options:
  --root DIR                 project root (default: current directory)
  --socket NAME              tmux socket

Examples:
  mx worker spawn --name auth --harness claude --task "Audit the auth flow"
  mx worker spawn --name tests --harness codex --task "Add tests for parser.rs"
  mx worker spawn --name audit --sandbox strict --mx-tools parent-only \
      --task "Read the config and report to me"
  mx worker open auth

Sandbox profiles live in [sandboxes.NAME]; see `mx init`. `--mx-tools`
limits which mx tools the worker may call: `all`, `parent-only`, or a
comma-separated list such as `message_parent,read_worker`.

The old top-level spellings (mx spawn, mx list, ...) still work as aliases.
"#;

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    match run(args) {
        Ok(code) => std::process::exit(code),
        Err(err) => {
            eprintln!("mx: {}", err);
            std::process::exit(1);
        }
    }
}

fn run(args: Vec<String>) -> Result<i32, String> {
    if args.is_empty() {
        let root = resolve_root(None)?;
        let cfg = Config::load(&root)?;
        let socket = socket_for(&cfg, &root, None);
        return run_tui(Some(root), Some(Tmux::new(&socket)));
    }
    if matches!(args[0].as_str(), "-h" | "--help" | "help") {
        println!("{}", HELP);
        return Ok(0);
    }
    if args[0] == "--version" || args[0] == "-V" {
        println!("mx {}", env!("CARGO_PKG_VERSION"));
        return Ok(0);
    }
    let (mut root_arg, mut socket_arg, mut rest) = extract_globals(&args)?;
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
                | "mcp"
                | "spawn"
                | "new"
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
    let root = resolve_root(root_arg.as_deref())?;
    if rest.first().is_some_and(|c| c == "doctor") {
        return cmd_doctor(&root, socket_arg);
    }
    // These commands must work even when the config is broken: they are how a
    // user repairs or installs the integration.
    if let Some(command) = rest.first() {
        match command.as_str() {
            "init" => return cmd_init(&root),
            "install" => return cmd_install(&root, &rest[1..]),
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
        "worker" | "workers" => {
            // `mx worker --help` and `mx worker spawn --help` are how an agent
            // discovers the interface; treat them as documentation, not errors.
            if tail.iter().any(|a| a == "--help" || a == "-h") {
                println!("{}", HELP);
                return Ok(0);
            }
            let Some(sub) = tail.first() else {
                return cmd_list(&root, &tmux, &[]);
            };
            let sub_args = &tail[1..];
            enforce_worker_policy(&root, sub, sub_args)?;
            match sub.as_str() {
                "list" | "ls" => cmd_list(&root, &tmux, sub_args),
                "spawn" | "new" | "start" => cmd_spawn(&root, &cfg, &tmux, sub_args),
                "open" | "attach" | "go" => cmd_open(&root, &tmux, sub_args),
                "send" | "message" => cmd_send(&root, &tmux, sub_args),
                "capture" | "tail" | "read" => cmd_capture(&root, &tmux, sub_args),
                "inbox" => cmd_inbox(&root, sub_args),
                "status" => cmd_status(&root, sub_args),
                "restart" => cmd_restart(&root, &cfg, &tmux, sub_args),
                "wait" => cmd_wait(&root, &tmux, sub_args),
                "kill" | "rm" | "delete" => cmd_kill(&root, &tmux, sub_args),
                other => Err(format!(
                    "unknown worker subcommand `{}`\n\n  mx worker list|spawn|open|send|capture|inbox|status|wait|restart|kill\n",
                    other
                )),
            }
        }
        // Legacy spellings kept so existing scripts keep working.
        "list" | "ls" => cmd_list(&root, &tmux, tail),
        "spawn" | "new" => cmd_spawn(&root, &cfg, &tmux, tail),
        "open" | "attach" | "go" => cmd_open(&root, &tmux, tail),
        "send" => cmd_send(&root, &tmux, tail),
        "capture" | "tail" => cmd_capture(&root, &tmux, tail),
        "status" => cmd_status(&root, tail),
        "back" | "home" => cmd_back(&cfg, &tmux, tail),
        "restart" => cmd_restart(&root, &cfg, &tmux, tail),
        "kill" | "rm" => cmd_kill(&root, &tmux, tail),
        // Handled before config loading so a broken config can be diagnosed.
        "doctor" => unreachable!("doctor is dispatched before config loading"),
        "mcp" => {
            if tail.first().is_some_and(|c| c == "install") {
                let mut failed = 0;
                for (name, result) in mcpconfig::install(&root, &cfg) {
                    match result {
                        Ok(setup) if setup.args.is_empty() && setup.files.is_empty() => {
                            println!("mcp         {:<8} not supported yet", name);
                        }
                        Ok(setup) => println!(
                            "mcp         {:<8} ready{} ({} file(s))",
                            name,
                            if setup.args.is_empty() {
                                " via project config"
                            } else {
                                " via launch args"
                            },
                            setup.files.len()
                        ),
                        Err(e) => {
                            println!("mcp         {:<8} failed: {}", name, e);
                            failed += 1;
                        }
                    }
                }
                if failed > 0 {
                    return Err(format!("{} harness(es) could not be configured", failed));
                }
                Ok(0)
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
        other => Err(format!("unknown command `{}`\n\n{}", other, HELP)),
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
        .map_err(|e| format!("cannot access {}: {}", start.display(), e))?;
    if explicit.is_none() {
        // MX_PROJECT is the project that owns this agent session. It must win
        // over cwd: a harness may run a command from a subdirectory or from
        // outside the tree, and children must stay in the same orchestration.
        if let Ok(project) = env::var("MX_PROJECT") {
            if !project.trim().is_empty() {
                let path = PathBuf::from(project.trim());
                return path
                    .canonicalize()
                    .map_err(|e| format!("invalid MX_PROJECT `{}`: {}", path.display(), e));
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
            Ok(desc) => println!("restored  {}", desc),
            Err(e) => {
                println!("failed    {}: {}", item.name, e);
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
        return Err("usage: mx install claude|codex|prime|pi|omp".to_string());
    };
    if let Some(option) = args.iter().find(|arg| arg.starts_with('-')) {
        return Err(format!(
            "unknown option '{}' for mx install\n\nusage: mx install claude|codex|prime|pi|omp",
            option
        ));
    }
    if let Some(extra) = args.get(1) {
        return Err(format!(
            "unexpected argument '{}' for mx install\n\nusage: mx install claude|codex|prime|pi|omp",
            extra
        ));
    }
    match mcpconfig::install_into_harness(root, harness) {
        Ok(files) => {
            println!("{} integration installed for {}", harness, root.display());
            for file in files {
                println!("  {}", file.display());
            }
            match mcpconfig::harness_kind(harness).as_str() {
                "codex" => println!("  restart codex, then check with `codex mcp list`"),
                "claude" => println!("  restart claude in this project, then check with `/mcp`"),
                "prime" => {
                    println!(
                        "  restart prime-agent, then run `await mcp.list_tools(\"mx\")` (user-level settings)"
                    )
                }
                "pi" => println!("  restart pi in this project, then check with `pi mcp list`"),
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
            println!("config already exists: {}", path.display());
        } else {
            let backup = path.with_extension("toml.invalid");
            let _ = fs::copy(&path, &backup);
            fs::write(&path, config::default_config_text())
                .map_err(|e| format!("cannot write {}: {}", path.display(), e))?;
            println!(
                "config was invalid; wrote a fresh one (backup: {})",
                backup.display()
            );
        }
    } else {
        fs::write(&path, config::default_config_text())
            .map_err(|e| format!("cannot write {}: {}", path.display(), e))?;
        println!("created {}", path.display());
    }
    let notes = project_state_dir(root).join("ORCHESTRATOR.md");
    if !notes.exists() {
        fs::write(&notes, config::orchestrator_instructions())
            .map_err(|e| format!("cannot write {}: {}", notes.display(), e))?;
    }
    println!(
        "Add this to your orchestrator instructions if useful:\n  See {}",
        notes.display()
    );
    Ok(0)
}

fn cmd_config(root: &Path, cfg: &Config) -> Result<i32, String> {
    println!("project root  {}", root.display());
    println!("project file  {}", project_config_path(root).display());
    println!("global file   {}", util::global_config_path().display());
    println!("default       {}", cfg.general.default_harness);
    println!("session prefix {}", cfg.general.session_prefix);
    println!();
    for h in &cfg.harnesses {
        let found = which(&first_token(&h.command));
        let mark = if found.is_some() { "ok" } else { "missing" };
        println!("{:<10} {:<14} {:<8} {}", h.name, h.label, mark, h.command);
    }
    Ok(0)
}

fn cmd_list(root: &Path, tmux: &Tmux, args: &[String]) -> Result<i32, String> {
    let json = args.iter().any(|a| a == "--json");
    let mut workers = registry::list(root)?;
    // Only Prime consumers need the config at this point; a project without
    // Prime workers must keep listing even if the file has become invalid.
    let cfg = if workers.iter().any(|w| worker::is_prime(&w.harness)) {
        Some(Config::load(root)?)
    } else {
        None
    };
    if let Some(cfg) = cfg.as_ref() {
        if let Some(warning) = refresh_statuses(root, cfg, tmux, &mut workers) {
            eprintln!("warning: {}", warning);
        }
    } else {
        refresh_tmux_statuses(tmux, &mut workers);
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
            a.name,
            a.harness,
            a.status_label(),
            human_age(a.updated),
            shorten_path(task, 70)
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
        args.first().map(String::as_str),
        std::env::var("MX_PARENT").ok().as_deref(),
    )?;
    let mut name = None;
    let mut harness = None;
    let mut task = None;
    let mut dir = None;
    let mut sandbox = None;
    let mut mx_tools = None;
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
                sandbox = Some(args.get(i + 1).ok_or("--sandbox needs a profile name")?.clone());
                i += 2;
            }
            "--mx-tools" => {
                mx_tools = Some(
                    args.get(i + 1)
                        .ok_or("--mx-tools needs `all`, `parent-only` or a list")?
                        .clone(),
                );
                i += 2;
            }
            "--open" => {
                open = true;
                i += 1;
            }
            other if other.starts_with('-') => {
                return Err(format!("unknown spawn option `{}`", other));
            }
            other => {
                if task.is_none() {
                    task = Some(other.to_string());
                } else {
                    return Err(format!("unexpected argument `{}`", other));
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
        },
    )?;
    for warning in &spawned.warnings {
        eprintln!("warning: {}", warning);
    }
    println!(
        "{}  {}  {}",
        spawned.agent.session, spawned.agent.name, spawned.agent.harness
    );
    if open {
        enter_agent(&spawned.agent, cfg, tmux)?;
    }
    Ok(0)
}

/// Apply this worker's mx tool policy to a `mx worker` subcommand.
fn enforce_worker_policy(root: &Path, sub: &str, args: &[String]) -> Result<(), String> {
    let parent = std::env::var("MX_PARENT").ok();
    enforce_worker_policy_for(root, sub, args.first().map(String::as_str), parent.as_deref())
}

/// The orchestrator (no `MX_AGENT`) is never restricted, and records without
/// a policy keep the historical unrestricted behaviour.
fn enforce_worker_policy_for(
    root: &Path,
    sub: &str,
    target: Option<&str>,
    parent: Option<&str>,
) -> Result<(), String> {
    let agent = std::env::var("MX_AGENT").unwrap_or_default();
    if agent.trim().is_empty() {
        return Ok(());
    }
    let Some(record) = registry::find(root, &agent)? else {
        return Ok(());
    };
    let Some(names) = record.mx_tools else {
        return Ok(());
    };
    let policy = crate::policy::ToolPolicy::from_names(names);
    // `mx back` and `mx worker open` are terminal navigation, not a tool, but
    // a restricted worker should not reach a sibling's session either.
    let tool = crate::policy::tool_for_command(sub, target, parent);
    match tool {
        Some(tool) if policy.allows(tool) => Ok(()),
        Some(tool) => Err(format!(
            "worker `{}` may not use `{}` (allowed: {})",
            agent,
            tool,
            policy.names().join(", ")
        )),
        None => Err(format!(
            "worker `{}` may not run `mx worker {}` (allowed: {})",
            agent,
            sub,
            policy.names().join(", ")
        )),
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
    let agent = find_agent(root, name)?;
    if !tmux.session_live(&agent.session) {
        return Err(format!("worker `{}` is not running", agent.name));
    }
    tmux.send_text(&agent.session, &text)?;
    let mut agent = agent;
    agent.status = "running".to_string();
    agent.updated = now_secs();
    registry::save(root, &agent)?;
    Ok(0)
}

fn cmd_capture(root: &Path, tmux: &Tmux, args: &[String]) -> Result<i32, String> {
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
    // remain-on-exit keeps the pane after the harness exits, and that final
    // output is exactly what an orchestrator wants to read. Refusing here
    // made the CLI disagree with the MCP `read_worker` tool.
    if !tmux.has_session(&agent.session) {
        return Err(format!("worker `{}` has no session", agent.name));
    }
    let raw = tmux.capture(&agent.session, lines)?;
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
                    other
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
                eprintln!("warning: {}", warning);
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
    let worker =
        registry::find(root, &name)?.ok_or_else(|| format!("unknown worker '{}'", name))?;
    let outcome = inbox::read(root, &worker, &options)?;
    for warning in &outcome.warnings {
        eprintln!("warning: {}", warning);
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
                worker.name,
                outcome.path.display()
            );
        }
    }
    Ok(0)
}

/// Human output: one prefixed line per message. A malformed line still
/// prints, marked as such, so nothing is swallowed silently.
fn print_inbox_lines(name: &str, outcome: &inbox::Outcome, out: &mut impl std::io::Write) {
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
    println!("{} {}", agent.name, agent.status);
    Ok(0)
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
        return Err(format!("orchestrator session `{}` is not running", target));
    }
    enter_session(&target, tmux)?;
    Ok(0)
}

fn cmd_wait(root: &Path, tmux: &Tmux, args: &[String]) -> Result<i32, String> {
    let mut timeout = 45u64;
    let mut names = Vec::new();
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
            other => {
                names.push(other.to_string());
                i += 1;
            }
        }
    }
    let names = if names.is_empty() { None } else { Some(names) };
    let report = worker::wait(root, tmux, names, timeout)?;
    println!("{}", report);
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
                        .ok_or("--mx-tools needs `all`, `parent-only` or a list")?
                        .clone(),
                );
                i += 2;
            }
            other if other.starts_with('-') => {
                return Err(format!(
                    "unknown restart option `{}`\n\nusage: mx worker restart NAME [--fresh] [--sandbox NAME|none] [--mx-tools all|parent-only|LIST]",
                    other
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
    println!("{} restarted in {}", agent.name, agent.session);
    Ok(0)
}

fn cmd_kill(root: &Path, tmux: &Tmux, args: &[String]) -> Result<i32, String> {
    let name = args.first().ok_or("mx kill needs an agent name")?;
    let forget = args.iter().any(|a| a == "--forget");
    worker::kill(root, tmux, name, forget)?;
    if forget {
        println!("{} removed", name);
    } else {
        println!("{} closed", name);
    }
    Ok(0)
}

fn cmd_doctor(root: &Path, socket_arg: Option<String>) -> Result<i32, String> {
    let mut problems = 0;
    println!("project     {}", root.display());
    println!("config      {}", project_config_path(root).display());
    let cfg = match Config::load(root) {
        Ok(cfg) => cfg,
        Err(e) => {
            println!("config      invalid: {}", e);
            return Err(format!("configuration error: {}", e));
        }
    };
    let tmux = Tmux::new(&socket_for(&cfg, root, socket_arg));
    if tmux.available() {
        println!(
            "tmux        ok{}",
            if tmux.socket.is_empty() {
                String::new()
            } else {
                format!(" (socket {})", tmux.socket)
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
            Some(path) => println!("harness     {:<8} ok  {}", h.name, path.display()),
            None => {
                println!(
                    "harness     {:<8} missing  {} (not installed{})",
                    h.name,
                    h.command,
                    if required { ", default harness" } else { "" }
                );
                if required {
                    problems += 1;
                }
            }
        }
        // Codex stalls on its first shell command when it is launched with an
        // interactive approval policy, and the stall looks like a busy worker.
        // `--no-alt-screen` keeps the scrollback that `capture` and `read`
        // inspect. Warn instead of failing: a user may have a deliberate setup.
        if !is_codex_harness(h) {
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
        match which(&sandbox.command) {
            Some(path) => println!(
                "sandbox     {:<8} ok  {}",
                sandbox.name,
                path.display()
            ),
            None => {
                println!(
                    "sandbox     {:<8} missing  {}",
                    sandbox.name, sandbox.command
                );
                problems += 1;
            }
        }
        if !sandbox.network {
            if crate::sandbox::network_isolation_available(&sandbox.command) {
                println!(
                    "sandbox     {:<8} network isolation available",
                    sandbox.name
                );
            } else {
                println!(
                    "sandbox     {:<8} network isolation unavailable; this profile will fail to start",
                    sandbox.name
                );
                problems += 1;
            }
        }
    }
    let state = project_state_dir(root);
    println!("state       {}", state.display());
    let workers = registry::list(root)?;
    // One snapshot instead of one subprocess per worker.
    let live_sessions: std::collections::HashSet<String> =
        tmux.sessions().into_iter().map(|s| s.name).collect();
    let live = workers
        .iter()
        .filter(|a| live_sessions.contains(&a.session))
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

/// Whether a harness entry is the built-in Codex UI. Name matching mirrors
/// `mcpconfig::harness_kind`: configured aliases such as `codex-fast` count.
fn is_codex_harness(h: &crate::config::Harness) -> bool {
    crate::mcpconfig::harness_kind(&h.name) == "codex"
}

fn find_agent(root: &Path, name: &str) -> Result<Worker, String> {
    if let Some(a) = registry::find(root, name)? {
        return Ok(a);
    }
    if let Some(a) = registry::list(root)?
        .into_iter()
        .find(|a| a.session == name)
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
                .map(|a| a.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )
    };
    Err(format!("unknown agent `{}` ({})", name, hint))
}

/// Use the socket the worker was created on. After the move to one server per
/// project, older workers still live on the shared default server.
fn worker_tmux(agent: &Worker, _current: &Tmux) -> Tmux {
    if agent.socket.is_empty() {
        Tmux::new("default")
    } else {
        Tmux::new(&agent.socket)
    }
}

fn enter_agent(agent: &Worker, _cfg: &Config, tmux: &Tmux) -> Result<i32, String> {
    let target = worker_tmux(agent, tmux);
    if !target.session_live(&agent.session) {
        return Err(format!(
            "session `{}` is gone (start it again with `mx worker restart {}`)",
            agent.session, agent.name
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

fn refresh_statuses(
    root: &Path,
    cfg: &Config,
    tmux: &Tmux,
    workers: &mut [Worker],
) -> Option<String> {
    worker::refresh_statuses(root, Some(cfg), tmux, workers)
}

/// Status refresh without loading the config or querying Prime Agent. Used by
/// `list` for projects that have no Prime worker, where a broken config must
/// not hide the registry.
fn refresh_tmux_statuses(tmux: &Tmux, workers: &mut [Worker]) {
    worker::refresh_statuses(Path::new("."), None, tmux, workers);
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
        preview_for: String::new(),
        toast: None,
        orchestrator: worker::orchestrator_session_for_tui(&tmux, &root),
        quit: false,
        size: (0, 0),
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
    let mut last_refresh = Instant::now() - Duration::from_secs(10);
    let mut last_preview = Instant::now() - Duration::from_secs(10);
    let mut last_size = (0usize, 0usize);
    let mut last_screen = u8::MAX;
    let mut dirty = true;
    let result = (|| -> Result<i32, String> {
        loop {
            if app.quit {
                break Ok(0);
            }
            let size = terminal.size();
            if size != last_size {
                last_size = size;
                app.size = size;
                dirty = true;
            }
            if dirty || last_refresh.elapsed() >= Duration::from_secs(2) {
                if last_refresh.elapsed() >= Duration::from_secs(1) {
                    match registry::list(&root) {
                        Ok(mut list) => {
                            if let Some(warning) =
                                refresh_statuses(&root, &app.cfg, &tmux, &mut list)
                            {
                                app.toast = Some((warning, now_secs()));
                            }
                            app.workers = list;
                        }
                        Err(e) => app.toast = Some((e, now_secs())),
                    }
                    last_refresh = Instant::now();
                }
                if app.selected >= app.workers.len() && !app.workers.is_empty() {
                    app.selected = app.workers.len() - 1;
                }
                let target = app.workers.get(app.selected).map(|a| a.session.clone());
                if let Some(session) = target {
                    if last_preview.elapsed() >= Duration::from_millis(1500)
                        || app.preview_for != session
                    {
                        if tmux.has_session(&session) {
                            match tmux.capture(&session, 60) {
                                Ok(raw) => {
                                    app.preview = sanitize_terminal_text(&raw)
                                        .lines()
                                        .rev()
                                        .take(24)
                                        .collect::<Vec<_>>()
                                        .into_iter()
                                        .rev()
                                        .collect::<Vec<_>>()
                                        .join("\n");
                                    app.preview_for = session;
                                }
                                Err(e) => {
                                    app.preview = format!("cannot read session: {}", e);
                                    app.preview_for = session;
                                }
                            }
                        } else {
                            app.preview = format!("session {} is not running", session);
                            app.preview_for = session;
                        }
                        last_preview = Instant::now();
                    }
                } else {
                    app.preview.clear();
                    app.preview_for.clear();
                }
                dirty = true;
            }
            if dirty {
                let screen = tui::screen_id(&app);
                let full_clear = screen != last_screen;
                last_screen = screen;
                let frame = tui::render(&app, size.0, size.1, full_clear);
                terminal
                    .draw(&frame)
                    .map_err(|e| format!("cannot draw: {}", e))?;
                dirty = false;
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
            if app.toast.as_ref().is_some_and(|(_, t)| now_secs() > *t + 4) {
                app.toast = None;
                dirty = true;
            }
        }
    })();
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
            let worker = app.workers.iter().find(|w| w.session == session).cloned();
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
            if let Err(e) = attached {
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
                },
            ) {
                Ok(spawned) => {
                    let warnings = spawned.warnings;
                    app.screen = Screen::Browse;
                    app.workers = registry::list(root)?;
                    app.selected = app.workers.iter().position(|a| a.name == name).unwrap_or(0);
                    app.preview_for.clear();
                    let message = if warnings.is_empty() {
                        format!("{} started", name)
                    } else {
                        format!("{} started ({})", name, warnings.join("; "))
                    };
                    app.toast = Some((message, now_secs()));
                }
                Err(e) => {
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
                Err(e) => app.toast = Some((e, now_secs())),
            }
            app.workers = registry::list(root)?;
            app.preview_for.clear();
            Ok(ActionFlow::Continue)
        }
        Action::Kill(name) => {
            match worker::kill(root, tmux, &name, false) {
                Ok(()) => app.toast = Some((format!("{} closed", name), now_secs())),
                Err(e) => app.toast = Some((e, now_secs())),
            }
            let mut list = registry::list(root)?;
            if let Some(warning) = refresh_statuses(root, &app.cfg, tmux, &mut list) {
                app.toast = Some((warning, now_secs()));
            }
            app.workers = list;
            app.preview_for.clear();
            Ok(ActionFlow::Continue)
        }
        Action::Delete(name) => {
            match worker::kill(root, tmux, &name, true) {
                Ok(()) => app.toast = Some((format!("{} deleted", name), now_secs())),
                Err(e) => app.toast = Some((e, now_secs())),
            }
            let mut list = registry::list(root)?;
            if let Some(warning) = refresh_statuses(root, &app.cfg, tmux, &mut list) {
                app.toast = Some((warning, now_secs()));
            }
            app.workers = list;
            if app.selected >= app.workers.len() && !app.workers.is_empty() {
                app.selected = app.workers.len() - 1;
            }
            app.preview_for.clear();
            Ok(ActionFlow::Continue)
        }
        Action::Status(name, status) => {
            match worker::set_status(root, &name, &status) {
                Ok(_) => app.toast = Some((format!("{} {}", name, status), now_secs())),
                Err(e) => app.toast = Some((e, now_secs())),
            }
            app.workers = registry::list(root)?;
            Ok(ActionFlow::Continue)
        }
    }
}
