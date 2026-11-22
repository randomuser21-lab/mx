//! The user-facing commands behind the dispatch in main.rs; the dispatch
//! stays there and every command lands here, so the file stays reviewable
//! and the policy gates stay visible next to the commands they guard.

use crate::config::{self, Config, NetworkMode};
use crate::dashboard::refresh_statuses;
use crate::help::{FEEDBACK_HELP, OBJECTIVE_HELP};
use crate::inbox;
use crate::log;
use crate::mcpconfig;
use crate::messages;
use crate::registry::{self, Worker};
use crate::socket_for;
use crate::tmux::{self, Tmux};
use crate::util::{
    self, ensure_dir, first_token, human_age, project_config_path, project_state_dir,
    sanitize_terminal_text, shorten_path, which,
};
use crate::worker::{self, SpawnRequest};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
pub(crate) fn cmd_restore(root: &Path, cfg: &Config, tmux: &Tmux) -> Result<i32, String> {
    let restored = worker::restore(root, cfg, tmux)?;
    if restored.is_empty() {
        println!("No worker to restore; every live session is still running.");
        return Ok(0);
    }
    let mut failed = 0;
    for item in restored {
        match item.result {
            Ok(desc) => println!("restored  {}", util::display_safe(&desc, false)),
            Err(e) => {
                println!(
                    "failed    {}: {}",
                    util::display_safe(&item.name, false),
                    util::display_safe(&e, false)
                );
                failed += 1;
            }
        }
    }
    if failed > 0 {
        return Err(format!("{} worker(s) could not be restored", failed));
    }
    Ok(0)
}

pub(crate) fn cmd_install(root: &Path, args: &[String]) -> Result<i32, String> {
    let Some(harness) = args.first() else {
        return Err("usage: mx install claude|codex|prime|pi|omp|freepi|freebuff|fx|jcode".to_string());
    };
    if let Some(option) = args.iter().find(|arg| arg.starts_with('-')) {
        return Err(format!(
            "unknown option '{}' for mx install\n\nusage: mx install claude|codex|prime|pi|omp|freepi|freebuff|fx|jcode",
            util::display_safe(option, false)
        ));
    }
    if let Some(extra) = args.get(1) {
        return Err(format!(
            "unexpected argument '{}' for mx install\n\nusage: mx install claude|codex|prime|pi|omp|freepi|freebuff|fx|jcode",
            util::display_safe(extra, false)
        ));
    }
    match mcpconfig::install_into_harness(root, harness) {
        Ok(files) => {
            println!(
                "{} integration installed for {}",
                util::display_safe(harness, false),
                util::display_safe(&root.display().to_string(), false)
            );
            for file in files {
                println!("  {}", util::display_safe(&file.display().to_string(), false));
            }
            match crate::harness::HarnessKind::from_name(harness).as_str() {
                "codex" => println!("  restart codex, then check with `codex mcp list`"),
                "claude" => println!("  restart claude in this project, then check with `/mcp`"),
                "prime" => {
                    println!(
                        "  restart prime-agent, then run `await mcp.list_tools(\"mx\")` (user-level settings)"
                    )
                }
                "pi" => println!("  restart pi in this project, then check with `pi mcp list`"),
                "freepi" => println!(
                    "  restart free-pi in this project, then check with `/mcp` (the project is trusted)"
                ),
                "freebuff" => println!(
                    "  restart freebuff in this project, then check its server list (`.agents/mcp.json`)"
                ),
                "fx" => println!(
                    "  restart fx in this project, then check with `fx mcp list`"
                ),
                "jcode" => println!(
                    "  restart jcode in this project, then check with `jcode mcp list`"
                ),
                _ => println!("  restart omp in this project, then check with `/tools`"),
            }
            Ok(0)
        }
        Err(e) => Err(e),
    }
}

pub(crate) fn cmd_init(root: &Path) -> Result<i32, String> {
    ensure_dir(&project_state_dir(root))
        .map_err(|e| format!("cannot create .multiplexeur: {}", e))?;
    let path = project_config_path(root);
    if path.exists() {
        // If the file does not parse, `init` is the repair command: keep the
        // broken file as a backup and write a fresh one.
        let valid = Config::load(root).is_ok();
        if valid {
            println!(
                "config already exists: {}",
                util::display_safe(&path.display().to_string(), false)
            );
        } else {
            let backup = path.with_extension("toml.invalid");
            let _ = fs::copy(&path, &backup);
            fs::write(&path, config::default_config_text())
                .map_err(|e| {
            format!(
                "cannot write {}: {}",
                util::display_safe(&path.display().to_string(), false),
                util::display_safe(&e.to_string(), false)
            )
        })?;
            println!(
                "config was invalid; wrote a fresh one (backup: {})",
                util::display_safe(&backup.display().to_string(), false)
            );
        }
    } else {
        fs::write(&path, config::default_config_text())
            .map_err(|e| {
            format!(
                "cannot write {}: {}",
                util::display_safe(&path.display().to_string(), false),
                util::display_safe(&e.to_string(), false)
            )
        })?;
        println!(
            "created {}",
            util::display_safe(&path.display().to_string(), false)
        );
    }
    let notes = project_state_dir(root).join("ORCHESTRATOR.md");
    if !notes.exists() {
        fs::write(&notes, config::orchestrator_instructions())
            .map_err(|e| {
            format!(
                "cannot write {}: {}",
                util::display_safe(&notes.display().to_string(), false),
                util::display_safe(&e.to_string(), false)
            )
        })?;
    }
    println!(
        "Add this to your orchestrator instructions if useful:\n  See {}",
        util::display_safe(&notes.display().to_string(), false)
    );
    Ok(0)
}

pub(crate) fn cmd_config(root: &Path, cfg: &Config) -> Result<i32, String> {
    println!(
        "project root  {}",
        util::display_safe(&root.display().to_string(), false)
    );
    println!(
        "project file  {}",
        util::display_safe(&project_config_path(root).display().to_string(), false)
    );
    println!(
        "global file   {}",
        util::display_safe(&util::global_config_path().display().to_string(), false)
    );
    // Harness names, labels and commands come from config, so a file with
    // escapes must not reach the terminal verbatim.
    println!(
        "default       {}",
        util::display_safe(&cfg.general.default_harness, false)
    );
    println!(
        "session prefix {}",
        util::display_safe(&cfg.general.session_prefix, false)
    );
    println!();
    for h in &cfg.harnesses {
        let mark = if !h.enabled {
            "disabled"
        } else if which(&first_token(&h.command)).is_some() {
            "ok"
        } else {
            "missing"
        };
        println!(
            "{:<10} {:<14} {:<8} {}",
            util::display_safe(&h.name, false),
            util::display_safe(&h.label, false),
            mark,
            util::display_safe(&h.command, false)
        );
    }
    Ok(0)
}

/// `mx models [HARNESS] [--json]`: the harness's model names, from its
/// `models_command` when configured, else its static `models` list.
pub(crate) fn cmd_models(cfg: &Config, args: &[String]) -> Result<i32, String> {
    let mut json = false;
    let mut harness = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => {
                json = true;
                i += 1;
            }
            other if !other.starts_with('-') && harness.is_none() => {
                harness = Some(other.to_string());
                i += 1;
            }
            other => {
                return Err(format!(
                    "unknown argument `{}`; usage: mx models [HARNESS] [--json]",
                    util::display_safe(other, false)
                ))
            }
        }
    }
    let name = harness.unwrap_or_else(|| cfg.general.default_harness.clone());
    let harness = resolve_harness(cfg, &name)?;
    let models = harness_models(harness)?;
    if json {
        let list = models
            .iter()
            .map(|m| registry::json_string(m))
            .collect::<Vec<_>>()
            .join(",");
        println!(
            r#"{{"harness":{},"models":[{}]}}"#,
            registry::json_string(&harness.name),
            list
        );
        return Ok(0);
    }
    if models.is_empty() {
        println!(
            "{}: no models known; {}",
            util::display_safe(&harness.name, false),
            if harness.models_command.is_empty() {
                "set models = [\"...\"] or models_command = [\"...\"] in its [harnesses.NAME] table"
            } else {
                "its models_command printed nothing"
            }
        );
        return Ok(0);
    }
    for model in &models {
        println!("{}", sanitize_terminal_text(model));
    }
    Ok(0)
}
/// Resolve a harness by name, listing the known ones when it is unknown.
pub(crate) fn resolve_harness<'a>(
    cfg: &'a Config,
    name: &str,
) -> Result<&'a crate::config::Harness, String> {
    cfg.harness(name).ok_or_else(|| {
        format!(
            "no harness `{}` configured (known: {})",
            util::display_safe(name, false),
            cfg.enabled_harnesses()
                .map(|h| h.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )
    })
}

/// A harness's model names: its `models_command` output when configured and
/// non-empty, else its static list. A `models_json_key` turns the output into
/// JSON and collects that object key in document order (OMP's `models --json`
/// prints a table of objects, each with a `selector`).
pub(crate) fn harness_models(harness: &crate::config::Harness) -> Result<Vec<String>, String> {
    if harness.models_command.is_empty() {
        return Ok(harness.models.clone());
    }
    let Some(stdout) = run_models_command(&harness.models_command)? else {
        return Ok(harness.models.clone());
    };
    let models = if harness.models_json_key.is_empty() {
        stdout
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
    } else {
        json_key_values(&stdout, &harness.models_json_key)
    };
    Ok(if models.is_empty() {
        harness.models.clone()
    } else {
        models
    })
}

/// Every string value stored under `key` in a JSON document, in document
/// order, at any depth. A document mx cannot parse yields no names rather
/// than an error: the harness's own table is not a contract.
fn json_key_values(text: &str, key: &str) -> Vec<String> {
    fn push_unique(out: &mut Vec<String>, value: &str) {
        if !out.iter().any(|seen| seen == value) {
            out.push(value.to_string());
        }
    }
    fn walk(value: &registry::Json, key: &str, out: &mut Vec<String>) {
        match value {
            registry::Json::Object(items) => {
                // The key may hold one string (OMP's per-model `selector`) or
                // the whole catalog as an array (fx's `ids`).
                if let Some(value) = items.iter().find(|(k, _)| k == key).map(|(_, v)| v) {
                    match value {
                        registry::Json::String(s) => push_unique(out, s),
                        registry::Json::Array(entries) => {
                            for entry in entries {
                                if let Some(s) = entry.as_str() {
                                    push_unique(out, s);
                                }
                            }
                        }
                        _ => {}
                    }
                }
                for (_, child) in items {
                    walk(child, key, out);
                }
            }
            registry::Json::Array(items) => {
                for child in items {
                    walk(child, key, out);
                }
            }
            _ => {}
        }
    }
    let Ok(value) = registry::Json::parse(text.trim()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    walk(&value, key, &mut out);
    out
}

/// Run a harness's `models_command` and return its stdout. stderr is only
/// surfaced on failure: harness CLIs chatter, and `mx models` reports names.
/// An argv array, so no shell ever re-splits it.
fn run_models_command(argv: &[String]) -> Result<Option<String>, String> {
    let Some((binary, rest)) = argv.split_first() else {
        return Ok(None);
    };
    let output = std::process::Command::new(binary)
        .args(rest)
        .output()
        .map_err(|e| {
            format!(
                "cannot run `{}`: {}",
                util::display_safe(binary, false),
                e
            )
        })?;
    if !output.status.success() {
        return Err(format!(
            "`{}` failed: {}",
            util::display_safe(binary, false),
            sanitize_terminal_text(&String::from_utf8_lossy(&output.stderr))
                .lines()
                .take(3)
                .collect::<Vec<_>>()
                .join(" | ")
        ));
    }
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    Ok(if stdout.trim().is_empty() {
        None
    } else {
        Some(stdout)
    })
}

pub(crate) fn cmd_list(root: &Path, args: &[String]) -> Result<i32, String> {
    let json = args.iter().any(|a| a == "--json");
    let mut objective = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => i += 1,
            "--objective" | "-O" => {
                objective = Some(args.get(i + 1).ok_or("--objective needs a name")?.clone());
                i += 2;
            }
            other => {
                return Err(format!(
                "unknown list option `{}`\n\n  usage: mx worker list [--json] [--objective NAME]",
                util::display_safe(other, false)
            ))
            }
        }
    }
    let mut workers = registry::list(root)?;
    if let Some(name) = objective.as_deref() {
        let slug = crate::objective::slug(name);
        workers.retain(|w| *w.objective == slug);
    }
    // Only Prime consumers need the config at this point; a project without
    // Prime workers must keep listing even if the file has become invalid.
    let cfg = if workers.iter().any(|w| {
        crate::harness::HarnessKind::from_name(&w.harness).status_source()
            == crate::harness::StatusSource::PrimeRoster
    }) {
        Some(Config::load(root)?)
    } else {
        None
    };
    if let Some(cfg) = cfg.as_ref() {
        if let Some(warning) = refresh_statuses(root, Some(cfg), &mut workers, false) {
            log::warning("status", &warning);
        }
    } else {
        refresh_statuses(root, None, &mut workers, false);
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
        "{:<22} {:<9} {:<9} {:<7} TASK",
        "NAME", "HARNESS", "STATUS", "AGE"
    );
    for a in &workers {
        let task = a.task.lines().next().unwrap_or("");
        println!(
            "{:<22} {:<9} {:<9} {:<7} {}",
            util::display_safe(&a.name, false),
            util::display_safe(&a.harness, false),
            util::display_safe(a.status_label(), false),
            human_age(a.updated),
            shorten_path(&util::display_safe(task, false), 70)
        );
    }
    Ok(0)
}

/// List the direct children of the calling worker. The native extensions use
/// this instead of `mx worker list`, so a `message_children`-only policy does
/// not need the broader `list_workers` capability.
pub(crate) fn cmd_children(root: &Path, args: &[String]) -> Result<i32, String> {
    let mut json = false;
    let mut depth: u64 = 1;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => {
                json = true;
                i += 1;
            }
            "--depth" | "-D" => {
                let raw = args.get(i + 1).ok_or("--depth needs a number")?;
                depth = raw.parse().map_err(|_| {
                    format!(
                        "invalid depth `{}`\n\n  usage: mx worker children [--json] [--depth N]",
                        util::display_safe(raw, false)
                    )
                })?;
                if depth == 0 {
                    return Err("--depth must be at least 1".to_string());
                }
                i += 2;
            }
            other => {
                return Err(format!(
                "unknown children option `{}`\n\n  usage: mx worker children [--json] [--depth N]",
                util::display_safe(other, false)
            ))
            }
        }
    }
    let me = worker::infer_parent(None);
    if me.trim().is_empty() {
        return Err(
            "mx worker children needs MX_AGENT or MX_WORKER; run it from inside a worker"
                .to_string(),
        );
    }
    let all = registry::list(root)?;
    let mut children: Vec<Worker> = all
        .iter()
        .filter(|w| {
            // depth 1 means the direct children, which is what this command
            // reported before it had a knob. Distinguishing that case keeps
            // the old answer exact even if the parent links contain a loop.
            if depth == 1 {
                return *w.parent == me;
            }
            let mut current = w.name.clone();
            for _ in 0..depth {
                let Some(worker) = all.iter().find(|a| a.name == current) else {
                    return false;
                };
                if *worker.parent == me {
                    return true;
                }
                if worker.parent.is_empty() {
                    return false;
                }
                current = worker.parent.clone();
            }
            false
        })
        .cloned()
        .collect();
    refresh_statuses(root, None, &mut children, false);
    if json {
        let items: Vec<String> = children.iter().map(registry::to_json_line).collect();
        println!("[{}]", items.join(","));
        return Ok(0);
    }
    if children.is_empty() {
        println!("No children.");
        return Ok(0);
    }
    for a in &children {
        println!(
            "{:<22} {:<9} {}",
            util::display_safe(&a.name, false),
            util::display_safe(a.status_label(), false),
            util::display_safe(&a.session, false)
        );
    }
    Ok(0)
}

pub(crate) fn cmd_spawn(root: &Path, cfg: &Config, tmux: &Tmux, args: &[String]) -> Result<i32, String> {
    // A restricted worker drives mx through the CLI as well as through MCP.
    // Refuse the command here so the policy is not just a prompt hint.
    enforce_worker_policy_for(
        root,
        "spawn",
        args,
        std::env::var("MX_PARENT").ok().as_deref(),
    )?;
    let mut name = None;
    let mut harness = None;
    let mut task = None;
    let mut dir = None;
    let mut sandbox = None;
    let mut mx_tools = None;
    let mut objective = String::new();
    let mut model = String::new();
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
                        .ok_or("--mx-tools needs `all`, `parent-only`, `none` or a list")?
                        .clone(),
                );
                i += 2;
            }
            "--objective" | "-O" => {
                objective = args
                    .get(i + 1)
                    .ok_or("--objective needs a name; see `mx objective list`")?
                    .clone();
                i += 2;
            }
            "--model" | "-m" => {
                model = args
                    .get(i + 1)
                    .ok_or("--model needs a model name; see `mx models`")?
                    .clone();
                i += 2;
            }
            "--open" => {
                open = true;
                i += 1;
            }
            other if other.starts_with('-') => {
                // Name the flags agents ask about by name: half of the
                // preflight in the wild is checking whether they exist.
                if other == "--brief" {
                    return Err(
                        "unknown spawn option `--brief`: not implemented yet; pass the text\n  through --task, or write a file and reference it from the task".to_string(),
                    );
                }
                if other == "--deadline" || other == "--warn-at" || other == "--on-deadline" {
                    return Err(format!(
                        "unknown spawn option `{}`: deadlines are not implemented yet; a\n  worker runs until it finishes or is killed",
                        util::display_safe(other, false)
                    ));
                }
                if other == "--label" {
                    return Err(
                        "unknown spawn option `--label`: not implemented yet; --name is the only\n  identifier, and it is shown verbatim in the dashboard".to_string(),
                    );
                }
                return Err(format!(
                    "unknown spawn option `{}`\n\n  run `mx worker spawn --help` for the options mx accepts",
                    util::display_safe(other, false)
                ));
            }
            other => {
                if task.is_none() {
                    task = Some(other.to_string());
                } else {
                    return Err(format!(
                        "unexpected argument `{}`",
                        util::display_safe(other, false)
                    ));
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
            objective,
            model,
        },
    )?;
    for warning in &spawned.warnings {
        log::warning("spawn", warning);
    }
    println!(
        "{}  {}  {}",
        util::display_safe(&spawned.agent.session, false),
        util::display_safe(&spawned.agent.name, false),
        util::display_safe(&spawned.agent.harness, false)
    );
    if open {
        enter_agent(&spawned.agent, cfg, tmux)?;
    }
    Ok(0)
}

/// Start several workers from one JSON specification.
///
/// The file is the same shape the MCP `spawn_team` tool takes, so a spec a
/// harness writes can be replayed by hand, and a spec debugged by hand can be
/// handed to a harness unchanged.
pub(crate) fn cmd_spawn_team(root: &Path, cfg: &Config, tmux: &Tmux, args: &[String]) -> Result<i32, String> {
    enforce_worker_policy_for(
        root,
        "spawn-team",
        args,
        std::env::var("MX_PARENT").ok().as_deref(),
    )?;
    let mut file = None;
    let mut open = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--open" => {
                open = true;
                i += 1;
            }
            "--file" | "-f" => {
                file = Some(
                    args.get(i + 1)
                        .ok_or("--file needs a path to a JSON team spec")?
                        .clone(),
                );
                i += 2;
            }
            other if other.starts_with('-') => {
                return Err(format!(
                    "unknown spawn-team option `{}`\n\n  usage: mx worker spawn-team --file SPEC.json [--open]\n  run `mx worker spawn-team --help` for the spec shape",
                    util::display_safe(other, false)
                ))
            }
            other => {
                if file.is_some() {
                    return Err("mx worker spawn-team takes one spec file".to_string());
                }
                file = Some(other.to_string());
                i += 1;
            }
        }
    }
    let path = file.ok_or(
        "mx worker spawn-team needs a spec file: mx worker spawn-team --file team.json\n\n  run `mx worker spawn-team --help` for the spec shape",
    )?;
    // The path is read raw, but every message that carries it is display text.
    let text = std::fs::read_to_string(&path).map_err(|e| {
        format!(
            "cannot read {}: {}",
            util::display_safe(&path, false),
            util::display_safe(&e.to_string(), false)
        )
    })?;
    let spec = registry::Json::parse(&text).map_err(|e| {
        format!(
            "{}: {}",
            util::display_safe(&path, false),
            util::display_safe(&e, false)
        )
    })?;
    let spec = worker::team_spec_from_json(&spec, &cfg.general.default_harness).map_err(|e| {
        format!(
            "{}: {}",
            util::display_safe(&path, false),
            util::display_safe(&e, false)
        )
    })?;
    let parent = std::env::var("MX_PARENT")
        .ok()
        .filter(|p| !p.trim().is_empty());
    // An absent parent means "infer it from the environment", which is what
    // `worker::infer_parent` does for a single spawn. A team must behave the
    // same way, or a harness-driven team would be rooted while its
    // individually spawned workers are not.
    let parent = match parent {
        Some(name) => Some(name),
        None => {
            let inferred = worker::infer_parent(None);
            if inferred.is_empty() {
                None
            } else {
                Some(inferred)
            }
        }
    };
    let requests = spec.requests(parent, &cfg.general.default_harness);
    let team = worker::spawn_team(root, cfg, tmux, requests)?;
    println!("{}", team.to_json());
    for spawned in &team.created {
        for warning in &spawned.warnings {
            log::warning(
                &format!("spawn-team {}", util::display_safe(&spawned.agent.name, false)),
                warning,
            );
        }
    }
    if open {
        if let Some(first) = team.created.first() {
            enter_agent(&first.agent, cfg, tmux)?;
        }
    }
    // A batch where nothing started is a failure even though the report was
    // produced: an orchestrator parsing the exit code must not read a
    // team of zero as success.
    if team.created.is_empty() {
        return Ok(1);
    }
    Ok(0)
}

/// Apply this worker's mx tool policy to a `mx worker` subcommand.
pub(crate) fn enforce_worker_policy(root: &Path, sub: &str, args: &[String]) -> Result<(), String> {
    let parent = std::env::var("MX_PARENT").ok();
    enforce_worker_policy_for(root, sub, args, parent.as_deref())
}

/// The worker driving this CLI process, resolved from its tmux pane (or its
/// controlling pty) before any environment variable. See
/// `worker::caller_identity`: an unset environment must not read as "the
/// orchestrator" for a restricted worker.
fn caller_name(root: &Path) -> Option<String> {
    crate::worker::caller_identity(root)
}

/// The worker identity from the environment alone. MX_AGENT can disappear
/// inside a harness subagent; MX_WORKER is the stable fallback mx sets for
/// exactly that case.
fn env_agent() -> Option<String> {
    env::var("MX_AGENT")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| env::var("MX_WORKER").ok().filter(|v| !v.trim().is_empty()))
}


/// The orchestrator (no identity) is never restricted, and records without a
/// policy keep the historical unrestricted behaviour. A restricted worker is
/// checked against its record, never its `MX_TOOLS`, and a pane whose record
/// was deleted is restricted to nothing.
/// Gate `mx objective`. Reading the shared goal is always allowed: the
/// document is world-readable inside `.multiplexeur` and the brief already
/// carries its text, so `list` and `show` hand a worker nothing it cannot
/// already see. Writing is the orchestrator's alone - rewriting the document
/// mid-flight would move the goal under a team that already read it - so a
/// restricted worker is refused outright instead of being mapped onto a tool
/// it happens to hold.
pub(crate) fn enforce_objective_policy(root: &Path, args: &[String]) -> Result<(), String> {
    let read_only = matches!(
        args.first().map(String::as_str),
        None | Some("list" | "ls" | "show" | "cat")
    );
    if read_only {
        return Ok(());
    }
    let Some(agent) = caller_name(root) else {
        return Ok(());
    };
    let Some(record) = registry::find(root, &agent)? else {
        return Ok(());
    };
    let Some(names) = record.mx_tools else {
        return Ok(());
    };
    let policy = crate::policy::ToolPolicy::from_names(names);
    if policy.is_unrestricted() {
        return Ok(());
    }
    Err(format!(
        "worker is restricted to: {} (not allowed: mx objective write; ask your parent to write it)",
        util::display_safe(&policy.describe(), false)
    ))
}

fn enforce_worker_policy_for(
    root: &Path,
    sub: &str,
    args: &[String],
    parent: Option<&str>,
) -> Result<(), String> {
    let Some(agent) = caller_name(root) else {
        return Ok(());
    };
    let policy = match registry::find(root, &agent)? {
        Some(record) => record
            .mx_tools
            .map(crate::policy::ToolPolicy::from_names)
            .unwrap_or_else(crate::policy::ToolPolicy::all),
        None => crate::policy::ToolPolicy::from_names(Vec::<String>::new()),
    };
    // The completion channel is not a tool a policy can take away: a worker
    // must be able to end, or a `none` worker leaves every wait blocked. The
    // command may only write the caller's own record (enforced in
    // cmd_submit_result), so opening it cannot touch a sibling.
    if matches!(sub, "submit-result" | "submit_result" | "submit") {
        return Ok(());
    }
    if policy.is_unrestricted() {
        return Ok(());
    }
    let describe = || util::display_safe(&policy.describe(), false);
    let tool = crate::policy::tool_for_command(sub, args.first().map(String::as_str), parent);
    let Some(tool) = tool else {
        return Err(format!(
            "mx worker {} is not allowed: it is not part of the mx tool surface (this worker may use: {})",
            util::display_safe(sub, false),
            describe()
        ));
    };
    if !policy.allows(tool) {
        return Err(format!(
            "mx worker {} is not allowed: it needs the `{}` capability (this worker may use: {})",
            util::display_safe(sub, false),
            util::display_safe(tool, false),
            describe()
        ));
    }
    if tool == "set_worker_status" && policy.status_self_only() {
        // `mx worker status NAME STATE` targets NAME; a one-word form is a
        // state for the caller. Under the socket identity, unsetting the
        // environment does not change who the caller is.
        let target = status_target(args).unwrap_or(agent.as_str());
        if target != agent {
            return Err(
                "tool set_worker_status:self does not allow setting another worker's status"
                    .to_string(),
            );
        }
    }
    Ok(())
}

fn status_target(args: &[String]) -> Option<&str> {
    const STATES: &[&str] = &["running", "waiting", "done", "error", "paused", "killed"];
    match (args.first(), args.get(1)) {
        (Some(name), Some(_)) => Some(name.as_str()),
        (Some(single), None) if STATES.contains(&single.as_str()) => None,
        (Some(name), None) => Some(name.as_str()),
        _ => None,
    }
}

pub(crate) fn cmd_open(root: &Path, tmux: &Tmux, args: &[String]) -> Result<i32, String> {
    let name = args.first().ok_or("mx open needs an agent name")?;
    let agent = find_agent(root, name)?;
    let cfg = Config::load(root)?;
    enter_agent(&agent, &cfg, tmux)
}

pub(crate) fn cmd_send(root: &Path, tmux: &Tmux, args: &[String]) -> Result<i32, String> {
    let name = args.first().ok_or("mx send needs an agent name")?;
    let text = args[1..].join(" ");
    if text.trim().is_empty() {
        return Err("mx send needs a message".to_string());
    }
    // Accept a session name too, then send through the locked helper so a
    // concurrent kill cannot be resurrected by the status write.
    let agent = find_agent(root, name)?;
    // Name the sender when the CLI runs inside a worker: the message log is
    // how a parent tells several children apart, and an empty `from` made
    // every child look like the same anonymous caller.
    let from = caller_name(root).unwrap_or_default();
    worker::send_as(root, tmux, &agent.name, &from, &text)?;
    Ok(0)
}

pub(crate) fn cmd_capture(root: &Path, _tmux: &Tmux, args: &[String]) -> Result<i32, String> {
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
    let target = worker::tmux_for(&agent);
    // remain-on-exit keeps the pane after the harness exits, and that final
    // output is exactly what an orchestrator wants to read. Refusing here
    // made the CLI disagree with the MCP `read_worker` tool.
    if !target.has_session(&agent.session) {
        return Err(format!(
            "worker `{}` has no session",
            util::display_safe(&agent.name, false)
        ));
    }
    let raw = target.capture(&agent.session, lines)?;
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
pub(crate) fn cmd_inbox(root: &Path, args: &[String]) -> Result<i32, String> {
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
                    util::display_safe(other, false)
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
                log::warning("inbox", warning);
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
    let name = match name {
        Some(name) => name,
        // Inside a worker the natural default is its own outbox: the CLI is
        // how a worker reads back what it reported, and requiring a name it
        // already carries in MX_AGENT was a papercut.
        None => env_agent().ok_or("mx worker inbox needs a worker name or --all")?,
    };
    let worker = registry::find(root, &name)?.ok_or_else(|| {
        format!(
            "unknown worker '{}'",
            util::display_safe(&name, false)
        )
    })?;
    let outcome = inbox::read(root, &worker, &options)?;
    for warning in &outcome.warnings {
        log::warning("inbox", warning);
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
                util::display_safe(&worker.name, false),
                util::display_safe(&outcome.path.display().to_string(), false)
            );
        }
    }
    Ok(0)
}

/// Human output: one prefixed line per message. A malformed line still
/// prints, marked as such, so nothing is swallowed silently.
fn print_inbox_lines(name: &str, outcome: &inbox::Outcome, out: &mut impl std::io::Write) {
    // `name` is a worker record name and `text` a line of its outbox: both are
    // untrusted display data on a human path.
    let name = crate::util::display_safe(name, false);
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

/// `mx worker messages NAME`: read what callers messaged this worker, as
/// `worker::send_as` appended it to the message log. The same surface as
/// `read_worker` with `messages: true`: a stored cursor advances on a plain
/// read, `--since` replays without consuming, `--reset` starts over.
pub(crate) fn cmd_messages(root: &Path, args: &[String]) -> Result<i32, String> {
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
                    "unknown messages option `{}`\n\nusage: mx worker messages [NAME] [--all] [--json] [--since CURSOR] [--reset]",
                    util::display_safe(other, false)
                ))
            }
            other => {
                if name.is_some() {
                    return Err("mx worker messages takes one worker name".to_string());
                }
                name = Some(other.to_string());
                i += 1;
            }
        }
    }
    let options = inbox::Options {
        since,
        reset,
        persist: since.is_none(),
    };
    if since.is_some() && all {
        return Err("--since takes one worker; it cannot be combined with --all".to_string());
    }
    if name.is_some() && all {
        return Err("mx worker messages takes a name or --all, not both".to_string());
    }
    if since.is_some() && reset {
        return Err("--since and --reset both choose a starting point; use one".to_string());
    }
    if all {
        let mut results = Vec::new();
        for worker in registry::list(root)? {
            if !messages::has_log(root, &worker.name) {
                continue;
            }
            let outcome = messages::read(root, &worker, &options)?;
            for warning in &outcome.warnings {
                log::warning("messages", warning);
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
    let name = name.ok_or("mx worker messages needs a worker name or --all")?;
    let worker = registry::find(root, &name)?.ok_or_else(|| {
        format!(
            "unknown worker '{}'",
            util::display_safe(&name, false)
        )
    })?;
    let outcome = messages::read(root, &worker, &options)?;
    for warning in &outcome.warnings {
        log::warning("messages", warning);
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
        // worker was never messaged", which JSON consumers read from the
        // null cursor instead.
        if outcome.present {
            print_inbox_lines(&worker.name, &outcome, &mut std::io::stdout());
        } else {
            println!(
                "{}: no messages yet ({})",
                util::display_safe(&worker.name, false),
                util::display_safe(&outcome.path.display().to_string(), false)
            );
        }
    }
    Ok(0)
}

/// `mx worker broadcast`: one message to every live worker of a scope, with
/// the same exclusion rule as the MCP tool (the caller and its ancestors are
/// never targets) and the same report.
pub(crate) fn cmd_broadcast(root: &Path, tmux: &Tmux, args: &[String]) -> Result<i32, String> {
    let mut objective: Option<String> = None;
    let mut parent: Option<String> = None;
    let mut message: Vec<String> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--objective" => {
                let value = args.get(i + 1).ok_or("--objective needs a name")?;
                if objective.is_some() {
                    return Err("--objective takes one objective".to_string());
                }
                objective = Some(value.clone());
                i += 2;
            }
            "--parent" => {
                let value = args.get(i + 1).ok_or("--parent needs a name")?;
                if parent.is_some() {
                    return Err("--parent takes one name".to_string());
                }
                parent = Some(value.clone());
                i += 2;
            }
            other if other.starts_with('-') && message.is_empty() => {
                return Err(format!(
                    "unknown broadcast option `{}`\n\nusage: mx worker broadcast --objective NAME|--parent NAME MESSAGE",
                    util::display_safe(other, false)
                ))
            }
            other => {
                message.push(other.to_string());
                i += 1;
            }
        }
    }
    let text = message.join(" ");
    if text.trim().is_empty() {
        return Err("mx worker broadcast needs a message".to_string());
    }
    let scope = match (objective, parent) {
        (Some(objective), _) => worker::BroadcastScope::Objective(objective),
        (None, Some(parent)) => worker::BroadcastScope::Parent(parent),
        (None, None) => {
            return Err(
                "mx worker broadcast needs --objective NAME or --parent NAME".to_string(),
            );
        }
    };
    // The plain CLI knows no caller identity outside a worker; the same
    // broadcast from inside a worker excludes the caller chain.
    let caller = caller_name(root).unwrap_or_default();
    let result = worker::broadcast(root, tmux, &caller, &scope, &text)?;
    println!(
        "Delivered to: {}. Failed: {}.",
        if result.delivered.is_empty() {
            "none".to_string()
        } else {
            result.delivered.join(", ")
        },
        if result.failed.is_empty() {
            "none".to_string()
        } else {
            result.failed.join("; ")
        }
    );
    if result.delivered.is_empty() {
        return Ok(1);
    }
    Ok(0)
}

pub(crate) fn cmd_status(root: &Path, args: &[String]) -> Result<i32, String> {
    const STATES: &[&str] = &["running", "waiting", "done", "error", "paused", "killed"];
    let env_agent = env_agent();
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
    println!(
        "{} {}",
        util::display_safe(&agent.name, false),
        util::display_safe(&agent.status, false)
    );
    Ok(0)
}

/// `mx worker submit-result`: record a structured result and set the status.
///
/// Two writes, in this order: the outbox line first, then the status. A
/// status without a line would make `wait_workers` return a worker whose
/// result a parent can never read.
pub(crate) fn cmd_submit_result(root: &Path, args: &[String]) -> Result<i32, String> {
    let mut name: Option<String> = None;
    let mut ok = true;
    let mut summary: Option<String> = None;
    let mut files: Vec<String> = Vec::new();
    let mut blocked: Option<String> = None;
    let mut from_stdin = false;
    let env_agent = env_agent();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--ok" => {
                ok = true;
                i += 1;
            }
            "--fail" | "--error" => {
                ok = false;
                i += 1;
            }
            "--stdin" => {
                from_stdin = true;
                i += 1;
            }
            "--summary" => {
                summary = Some(
                    args.get(i + 1)
                        .ok_or("--summary needs text")?
                        .to_string(),
                );
                i += 2;
            }
            "--files" => {
                let value = args.get(i + 1).ok_or("--files needs a list")?;
                files = value
                    .split(',')
                    .map(|f| f.trim())
                    .filter(|f| !f.is_empty())
                    .map(|f| f.to_string())
                    .collect();
                i += 2;
            }
            "--blocked" => {
                blocked = Some(args.get(i + 1).ok_or("--blocked needs text")?.to_string());
                i += 2;
            }
            other if other.starts_with('-') => {
                return Err(format!(
                    "unknown submit-result option `{}`\n\nusage: mx worker submit-result [--ok|--fail] [--summary TEXT] [--files A,B] [--blocked TEXT] [--stdin] [NAME]",
                    util::display_safe(other, false)
                ))
            }
            other => {
                if name.is_some() {
                    return Err("mx worker submit-result takes one worker name".to_string());
                }
                name = Some(other.to_string());
                i += 1;
            }
        }
    }
    if from_stdin && summary.is_some() {
        return Err("--stdin and --summary both give the summary; use one".to_string());
    }
    if from_stdin {
        let mut text = String::new();
        std::io::Read::read_to_string(&mut std::io::stdin(), &mut text)
            .map_err(|e| format!("cannot read stdin: {}", e))?;
        summary = Some(text.trim().to_string());
    }
    let name = match (name, env_agent) {
        (Some(name), _) => name,
        (None, Some(agent)) => agent,
        (None, None) => {
            return Err(
                "mx worker submit-result needs a worker name, or MX_AGENT/MX_WORKER when called from inside a worker"
                    .to_string(),
            )
        }
    };
    // The completion channel is open to every policy, so it must not become a
    // way to write another worker's record. A caller with a record may submit
    // only its own result; the orchestrator has no record and may name one.
    if let Some(caller) = caller_name(root) {
        if caller != name {
            return Err(format!(
                "worker `{}` may only submit its own result (not `{}`)",
                util::display_safe(&caller, false),
                util::display_safe(&name, false)
            ));
        }
    }
    let worker = registry::find(root, &name)?
        .ok_or_else(|| format!("unknown worker `{}`", util::display_safe(&name, false)))?;
    let summary = summary.unwrap_or_default();
    let blocked = blocked.unwrap_or_default();
    // The line format has no room for a newline: a second line would be read
    // as a second report. Multi-line summaries (--stdin) are folded to spaces.
    let line = inbox::result_line(&inbox::ResultLine {
        ok,
        status: if ok { "done" } else { "error" },
        summary: &fold_lines(&summary),
        files: &files,
        blocked: &fold_lines(&blocked),
    });
    let path = inbox::append_line(&worker, &line)?;
    let agent = worker::set_status(root, &name, if ok { "done" } else { "error" })?;
    println!(
        "{} {} {}",
        util::display_safe(&agent.name, false),
        util::display_safe(&agent.status, false),
        util::display_safe(&path.display().to_string(), false)
    );
    Ok(0)
}

/// The machine-wide feedback box. `report` is what agents and the OMP native
/// tool call; `list` and `path` are for the human collecting the reports.
pub(crate) fn cmd_feedback(root: &Path, args: &[String]) -> Result<i32, String> {
    let Some(sub) = args.first().map(String::as_str) else {
        print!("{}", FEEDBACK_HELP);
        return Ok(0);
    };
    let tail = &args[1..];
    match sub {
        "report" | "submit" => {
            let mut feedback: Option<String> = None;
            let mut context = String::new();
            let mut from_stdin = false;
            let mut i = 0;
            while i < tail.len() {
                match tail[i].as_str() {
                    "--feedback" | "--message" => {
                        feedback = Some(
                            tail.get(i + 1)
                                .ok_or("mx feedback report --feedback needs text")?
                                .clone(),
                        );
                        i += 2;
                    }
                    "--context" => {
                        context = tail
                            .get(i + 1)
                            .ok_or("mx feedback report --context needs text")?
                            .clone();
                        i += 2;
                    }
                    "--stdin" => {
                        from_stdin = true;
                        i += 1;
                    }
                    other => {
                        return Err(format!(
                            "unknown feedback report option `{other}`\n\n  mx feedback report --feedback TEXT [--context TEXT] [--stdin]"
                        ));
                    }
                }
            }
            if from_stdin {
                let mut text = String::new();
                std::io::Read::read_to_string(&mut std::io::stdin(), &mut text)
                    .map_err(|e| format!("cannot read feedback from stdin: {e}"))?;
                feedback = Some(text);
            }
            let feedback = feedback.ok_or(
                "mx feedback report needs --feedback TEXT (or --stdin); see `mx feedback --help`",
            )?;
            if feedback.trim().is_empty() {
                return Err("feedback must not be empty".to_string());
            }
            let file = crate::feedback::path();
            let entry = crate::feedback::new(root, feedback, context);
            crate::feedback::append(&file, &entry)?;
            println!(
                "Feedback saved to {}. Thanks — it is kept on this machine, not in the project.",
                file.display()
            );
            Ok(0)
        }
        "list" | "ls" => {
            let mut json = false;
            let mut limit: Option<usize> = None;
            let mut i = 0;
            while i < tail.len() {
                match tail[i].as_str() {
                    "--json" => {
                        json = true;
                        i += 1;
                    }
                    "--limit" => {
                        let value = tail
                            .get(i + 1)
                            .ok_or("mx feedback list --limit needs a number")?;
                        limit = Some(value.parse().map_err(|_| {
                            format!("invalid --limit `{value}`; expected a positive integer")
                        })?);
                        i += 2;
                    }
                    other => {
                        return Err(format!(
                            "unknown feedback list option `{other}`\n\n  mx feedback list [--json] [--limit N]"
                        ));
                    }
                }
            }
            let mut entries = crate::feedback::read(&crate::feedback::path());
            if let Some(limit) = limit {
                if entries.len() > limit {
                    let from = entries.len() - limit;
                    entries.drain(..from);
                }
            }
            if json {
                let lines: Vec<String> = entries
                    .iter()
                    .map(|entry| entry.to_json_line())
                    .collect();
                println!("[{}]", lines.join(","));
            } else if entries.is_empty() {
                println!(
                    "No feedback yet. Agents can report with the `report_feedback` tool or\n`mx feedback report --feedback TEXT --context TEXT`."
                );
            } else {
                for entry in &entries {
                    print!("{}", entry.display());
                    println!();
                }
            }
            Ok(0)
        }
        "path" => {
            println!("{}", crate::feedback::path().display());
            Ok(0)
        }
        other => Err(format!(
            "unknown feedback subcommand `{other}`\n\n  mx feedback report|list|path"
        )),
    }
}

/// The shared objective document a team of workers answers to. Written by the
/// orchestrator, read at spawn time: `mx worker spawn --objective NAME` records
/// the slug and folds the text into the brief of every worker that carries it.
pub(crate) fn cmd_objective(root: &Path, args: &[String]) -> Result<i32, String> {
    let Some(sub) = args.first().map(String::as_str) else {
        print!("{}", OBJECTIVE_HELP);
        return Ok(0);
    };
    let rest = &args[1..];
    match sub {
        "list" | "ls" => {
            let json = rest.iter().any(|a| a == "--json");
            let workers = registry::list(root)?;
            let entries = crate::objective::list(root);
            if json {
                let items: Vec<String> = entries
                    .iter()
                    .map(|(slug, path)| {
                        let count = workers.iter().filter(|w| &*w.objective == slug.as_str()).count();
                        format!(
                            "{{\"objective\":{},\"workers\":{},\"path\":{}}}",
                            registry::json_string(slug),
                            count,
                            registry::json_string(&path.display().to_string())
                        )
                    })
                    .collect();
                println!("[{}]", items.join(","));
                return Ok(0);
            }
            // A worker may carry an objective whose document was never
            // written, or was removed later. Naming them keeps the count from
            // silently disagreeing with `mx worker list`.
            let mut orphans: Vec<&str> = workers
                .iter()
                .filter(|w| !w.objective.is_empty() && !entries.iter().any(|(s, _)| s == &*w.objective))
                .map(|w| &*w.objective)
                .collect();
            orphans.sort();
            orphans.dedup();
            if entries.is_empty() && orphans.is_empty() {
                println!(
                    "No objectives yet. Create one with `mx objective write NAME \"goal\"`, then\nspawn a team with `mx worker spawn --objective NAME ...`."
                );
                return Ok(0);
            }
            if !entries.is_empty() {
                println!("{:<28} {:<8} FILE", "OBJECTIVE", "WORKERS");
                for (slug, path) in &entries {
                    let count = workers.iter().filter(|w| &*w.objective == slug.as_str()).count();
                    println!(
                        "{:<28} {:<8} {}",
                        util::display_safe(slug, false),
                        count,
                        shorten_path(&util::display_safe(&path.display().to_string(), false), 60)
                    );
                }
            }
            if !orphans.is_empty() {
                println!();
                let named: Vec<String> = orphans
                    .iter()
                    .map(|slug| util::display_safe(slug, false))
                    .collect();
                println!("workers with no document: {}", named.join(", "));
            }
            Ok(0)
        }
        "show" | "cat" => {
            let name = rest
                .first()
                .ok_or("mx objective show needs a name; see `mx objective list`")?;
            let slug = crate::objective::slug(name);
            match crate::objective::read(root, &slug) {
                Some(text) if !text.is_empty() => {
                    // The document is written by the orchestrator but lives in
                    // a file mx does not control: keep its line breaks, drop
                    // any escape or control character.
                    println!("{}", util::display_safe(&text, true));
                    Ok(0)
                }
                Some(_) => {
                    println!("{}: the document is empty", util::display_safe(&slug, false));
                    Ok(0)
                }
                None => Err(format!(
                    "no objective named `{}` ({}); see `mx objective list`",
                    util::display_safe(&slug, false),
                    util::display_safe(&crate::objective::path(root, &slug).display().to_string(), false)
                )),
            }
        }
        "write" | "new" | "set" => {
            let mut stdin = false;
            let mut force = false;
            let mut name = None;
            let mut words = Vec::new();
            for arg in rest {
                match arg.as_str() {
                    "--stdin" => stdin = true,
                    "--force" | "-f" => force = true,
                    other if other.starts_with('-') => {
                        return Err(format!(
                            "unknown objective option `{}`\n\n  usage: mx objective write NAME [TEXT...] [--stdin] [--force]",
                            util::display_safe(other, false)
                        ))
                    }
                    other => {
                        if name.is_none() {
                            name = Some(other.to_string());
                        } else {
                            words.push(other.to_string());
                        }
                    }
                }
            }
            let name = name.ok_or("mx objective write needs a name")?;
            let slug = crate::objective::slug(&name);
            let mut text = if stdin {
                let mut buffer = String::new();
                std::io::Read::read_to_string(&mut std::io::stdin(), &mut buffer)
                    .map_err(|e| format!("cannot read stdin: {}", e))?;
                buffer
            } else {
                words.join(" ")
            };
            if text.trim().is_empty() {
                return Err(
                    "the objective text is empty; pass it as an argument or with --stdin".to_string(),
                );
            }
            if !text.ends_with('\n') {
                text.push('\n');
            }
            let existing = crate::objective::path(root, &slug);
            if existing.is_file() && !force {
                return Err(format!(
                    "objective `{}` already exists ({}); pass --force to replace it",
                    util::display_safe(&slug, false),
                    util::display_safe(&existing.display().to_string(), false)
                ));
            }
            let path = crate::objective::write(root, &slug, &text)?;
            println!(
                "{} {}",
                util::display_safe(&slug, false),
                util::display_safe(&path.display().to_string(), false)
            );
            Ok(0)
        }
        "rm" | "remove" | "delete" => {
            let name = rest
                .first()
                .ok_or("mx objective rm needs a name; see `mx objective list`")?;
            let slug = crate::objective::slug(name);
            crate::objective::remove(root, &slug)?;
            println!("removed {}", util::display_safe(&slug, false));
            Ok(0)
        }
        other => Err(format!(
            "unknown objective subcommand `{}`\n\n  mx objective list|show|write|rm\n  mx objective --help explains the file",
            util::display_safe(other, false)
        )),
    }
}

/// Anything that has to fit on one JSONL line cannot carry a line break.
fn fold_lines(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(crate) fn cmd_back(cfg: &Config, tmux: &Tmux, args: &[String]) -> Result<i32, String> {
    let target = args.first().cloned().unwrap_or_else(|| {
        if !cfg.general.orchestrator_session.trim().is_empty() {
            cfg.general.orchestrator_session.trim().to_string()
        } else {
            env::var("MX_ORCHESTRATOR").unwrap_or_default()
        }
    });
    if target.trim().is_empty() {
        return Err(
            "no orchestrator session known; pass one explicitly: mx back SESSION".to_string(),
        );
    }
    if !tmux.has_session(&target) {
        return Err(format!(
            "orchestrator session `{}` is not running",
            util::display_safe(&target, false)
        ));
    }
    enter_session(&target, tmux)?;
    Ok(0)
}

pub(crate) fn cmd_wait(root: &Path, args: &[String]) -> Result<i32, String> {
    let mut timeout = 45u64;
    let mut names = Vec::new();
    let mut objective = String::new();
    let mut parent = None;
    let mut idle_settle = None;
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
            "--objective" | "-O" => {
                objective = args
                    .get(i + 1)
                    .ok_or("--objective needs a name; see `mx objective list`")?
                    .clone();
                i += 2;
            }
            "--parent" => {
                let value = args
                    .get(i + 1)
                    .ok_or("--parent needs a worker name, or an empty string for the roots")?
                    .clone();
                parent = Some(value);
                i += 2;
            }
            "--idle" => {
                idle_settle = Some(true);
                i += 1;
            }
            "--no-idle" => {
                idle_settle = Some(false);
                i += 1;
            }
            other if other.starts_with('-') => {
                return Err(format!(
                    "unknown wait option `{}`\n\n  usage: mx worker wait [NAME...] [--objective NAME] [--parent NAME]\n     [--idle|--no-idle] [--timeout SEC]",
                    util::display_safe(other, false)
                ));
            }
            other => {
                names.push(other.to_string());
                i += 1;
            }
        }
    }
    let names = if names.is_empty() { None } else { Some(names) };
    // A scoped wait - by name, objective or parent - defaults to the strict
    // rule: only a reported status ends it. An explicit list of names is a
    // scope too: a quiet model that is merely thinking must not be reported
    // as finished while its status is still running.
    let scoped = names.is_some() || !objective.trim().is_empty() || parent.is_some();
    let idle_settle = idle_settle.unwrap_or(!scoped);
    let report = worker::wait(
        root,
        &worker::WaitRequest {
            names,
            objective,
            parent,
            idle_settle,
            timeout_secs: timeout,
        },
    )?;
    // The report names workers and their statuses, both read from records.
    println!("{}", util::display_safe(&report, false));
    Ok(0)
}

pub(crate) fn cmd_restart(root: &Path, cfg: &Config, tmux: &Tmux, args: &[String]) -> Result<i32, String> {
    let mut name = None;
    let mut fresh = false;
    let mut sandbox = None;
    let mut mx_tools = None;
    let mut model = None;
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
                        .ok_or("--mx-tools needs `all`, `parent-only`, `none` or a list")?
                        .clone(),
                );
                i += 2;
            }
            "--model" => {
                model = Some(
                    args.get(i + 1)
                        .ok_or("--model needs a name (an empty value clears it)")?
                        .clone(),
                );
                i += 2;
            }
            other if other.starts_with('-') => {
                return Err(format!(
                    "unknown restart option `{}`\n\nusage: mx worker restart NAME [--fresh] [--sandbox NAME|none] [--mx-tools all|parent-only|none|LIST] [--model NAME]",
                    util::display_safe(other, false)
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
    let options = worker::RestartOptions {
        fresh,
        sandbox,
        mx_tools,
        model,
    };
    let agent = worker::restart_with(root, cfg, tmux, &name, options)?;
    println!(
        "{} restarted in {}",
        util::display_safe(&agent.name, false),
        util::display_safe(&agent.session, false)
    );
    Ok(0)
}

pub(crate) fn cmd_kill(root: &Path, tmux: &Tmux, args: &[String]) -> Result<i32, String> {
    // "mx worker rm --purge NAME" and "mx worker kill NAME --purge" both put
    // the flag where the other expects the payload, so scan every position.
    // A worker name may itself start with dashes - the spawn path accepts
    // them - so an option-looking argument is only rejected when no record
    // carries that exact name. Without this, `kill --weird` could never
    // close the worker `spawn --name --weird` had just created.
    let named = |a: &String| registry::find(root, a).ok().flatten().is_some();
    if let Some(other) = args
        .iter()
        .find(|a| a.starts_with("--") && *a != "--forget" && !named(a))
    {
        if other == "--purge" {
            return Err(
                "unknown kill option `--purge`: not implemented yet; kill closes the tmux\n  session and keeps the record (--forget removes the record)".to_string(),
            );
        }
        return Err(format!(
            "unknown kill option `{}`\n\n  usage: mx worker kill NAME [--forget]",
            util::display_safe(other, false)
        ));
    }
    // The flag may precede the name ("kill --forget NAME"); taking the
    // first argument blindly made `--forget` the worker name, so the command
    // printed success while removing nothing.
    let forget = args.iter().any(|a| a == "--forget");
    let name = args
        .iter()
        // Skip only the flag itself: a worker name may legally start with a
        // single dash, and rejecting it was a regression.
        .find(|a| a.as_str() != "--forget")
        .ok_or("mx kill needs an agent name")?;
    worker::kill(root, tmux, name, forget)?;
    if forget {
        println!("{} removed", util::display_safe(name, false));
    } else {
        println!("{} closed", util::display_safe(name, false));
    }
    Ok(0)
}

/// Harness name a sandbox probe uses: a fresh /bin/sh, never a configured one.
const PROBE_HARNESS: &str = "mx-sandbox-probe";

/// One named check a probe performed.
struct SandboxCheck {
    label: String,
    ok: bool,
}

/// What a probe observed for a single profile.
struct SandboxReport {
    profile: String,
    launched: bool,
    detail: String,
    output: String,
    checks: Vec<SandboxCheck>,
}

impl SandboxReport {
    fn ok(&self) -> bool {
        self.launched && self.checks.iter().all(|check| check.ok)
    }

    fn human(&self) -> String {
        use std::fmt::Write as _;
        let mut out = String::new();
        // Profile names, probe details and check labels come from config and
        // from a launched process, so they are untrusted display data.
        let profile = crate::util::display_safe(&self.profile, false);
        if self.launched && self.ok() {
            let _ = writeln!(out, "sandbox {}   ok", profile);
        } else if self.launched {
            let _ = writeln!(out, "sandbox {}   FAILED", profile);
        } else {
            let _ = writeln!(
                out,
                "sandbox {}   did not launch: {}",
                profile,
                crate::util::display_safe(&self.detail, false)
            );
        }
        for check in &self.checks {
            let mark = if check.ok { "ok" } else { "failed" };
            let _ = writeln!(
                out,
                "    {:<28} {}",
                crate::util::display_safe(&check.label, false),
                mark
            );
        }
        out
    }

    fn to_json_line(&self) -> String {
        let checks: Vec<String> = self
            .checks
            .iter()
            .map(|check| {
                format!(
                    r#"{{"name":{},"ok":{}}}"#,
                    registry::json_string(&check.label),
                    check.ok
                )
            })
            .collect();
        format!(
            r#"{{"profile":{},"launched":{},"ok":{},"detail":{},"checks":[{}],"output":{}}}"#,
            registry::json_string(&self.profile),
            self.launched,
            self.ok(),
            registry::json_string(&self.detail),
            checks.join(","),
            registry::json_string(&self.output)
        )
    }
}

/// Worker name for a profile probe: Latin, short, and safe to clean up.
fn probe_worker_name(profile: &str) -> String {
    let mut name = String::from("mx-sbprobe-");
    for c in profile.chars() {
        if name.chars().count() >= 44 {
            break;
        }
        if c.is_ascii_alphanumeric() || "-_.".contains(c) {
            name.push(c);
        } else {
            name.push('.');
        }
    }
    name
}

/// Launch a throwaway worker inside one profile and report what it isolates.
/// mx doctor checks the wrapper binary and the network probe; only a real
/// spawn proves the profile starts and that the mounts hold.
fn probe_sandbox(root: &Path, cfg: &Config, tmux: &Tmux, profile: &str) -> SandboxReport {
    let unlaunched = |detail: String| SandboxReport {
        profile: profile.to_string(),
        launched: false,
        detail,
        output: String::new(),
        checks: Vec::new(),
    };
    let name = probe_worker_name(profile);
    // A previous run may have died between spawn and cleanup.
    let _ = worker::kill(root, tmux, &name, true);
    let dir = std::env::temp_dir().join(format!("mx-sandbox-test-{}-{}", name, std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    if let Err(e) = ensure_dir(&dir) {
        return unlaunched(e.to_string());
    }
    let channel = registry::status_channel(root, &name);
    let state = project_state_dir(root);
    let mut script = String::new();
    script.push_str("echo mxprobe-start; ");
    script.push_str("echo mxprobe-uid=$(id -u); ");
    script.push_str("if ( : > ./mxprobe-write ) 2>/dev/null; then echo mxprobe-cwd=yes; else echo mxprobe-cwd=no; fi; ");
    script.push_str(&format!(
        "if ( : > {} ) 2>/dev/null; then echo mxprobe-state=writable; else echo mxprobe-state=readonly; fi; ",
        crate::util::shell_quote(&state.join("mxprobe-nope").display().to_string())
    ));
    script.push_str(&format!(
        r#"if ( echo done; date +%s ) > "{}" 2>/dev/null; then echo mxprobe-channel=yes; else echo mxprobe-channel=no; fi; "#,
        channel.display()
    ));
    script.push_str("echo mxprobe-end; sleep 8");
    let mut probe_cfg = cfg.clone();
    probe_cfg.harnesses.push(crate::config::Harness {
        name: PROBE_HARNESS.to_string(),
        label: "Sandbox probe".to_string(),
        command: "/bin/sh".to_string(),
        args: vec!["-c".to_string()],
        prompt: "{task}".to_string(),
        brief_args: Vec::new(),
        resume_args: Vec::new(),
        model_args: Vec::new(),
        models: Vec::new(),
        models_command: Vec::new(),
        models_json_key: String::new(),
        enabled: true,
    });
    let spawned = match worker::spawn(
        root,
        &probe_cfg,
        tmux,
        SpawnRequest {
            name: name.clone(),
            harness: PROBE_HARNESS.to_string(),
            task: script,
            dir: Some(dir.clone()),
            resume: false,
            fresh: true,
            created: None,
            orchestrator: None,
            parent: None,
            prime_session_file: None,
            prime_session_id: None,
            sandbox: Some(profile.to_string()),
            mx_tools: Some("none".to_string()),
            objective: String::new(),
            model: String::new(),
        },
    ) {
        Ok(spawned) => spawned,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&dir);
            return unlaunched(e);
        }
    };
    let mut output = String::new();
    for _ in 0..15 {
        if let Ok(raw) = worker::tmux_for(&spawned.agent).capture(&spawned.agent.session, 200) {
            output = sanitize_terminal_text(&raw);
            if output.contains("mxprobe-end") {
                break;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    let channel_text = std::fs::read_to_string(&channel).unwrap_or_default();
    let channel_ok = channel_text.lines().next().map(str::trim) == Some("done");
    // A writable `.multiplexeur` is the failure this check looks for; never
    // leave the probe file behind when the profile is misconfigured.
    let _ = std::fs::remove_file(state.join("mxprobe-nope"));
    let uid = output
        .lines()
        .find(|line| line.contains("mxprobe-uid="))
        .map(|line| line.trim().to_string())
        .unwrap_or_else(|| "no probe output".to_string());
    let checks = vec![
        SandboxCheck {
            label: "worker dir writable".to_string(),
            ok: output.contains("mxprobe-cwd=yes"),
        },
        SandboxCheck {
            label: ".multiplexeur read-only".to_string(),
            ok: output.contains("mxprobe-state=readonly"),
        },
        SandboxCheck {
            label: "status channel writable".to_string(),
            ok: channel_ok,
        },
    ];
    let _ = worker::kill(root, tmux, &name, true);
    let _ = std::fs::remove_dir_all(&dir);
    SandboxReport {
        profile: profile.to_string(),
        launched: true,
        detail: uid,
        output,
        checks,
    }
}

/// mx sandbox test [NAME] [--json] — launch a throwaway worker in each profile
/// (or a single NAME) and report what the isolation actually does. It is the
/// command that catches a profile which resolves but cannot start.
pub(crate) fn cmd_sandbox_test(root: &Path, socket_arg: Option<String>, args: &[String]) -> Result<i32, String> {
    let json = args.iter().any(|a| a == "--json");
    let requested = args.iter().find(|a| !a.starts_with("-")).map(|a| a.to_string());
    let cfg = Config::load(root)?;
    let tmux = Tmux::new(&socket_for(&cfg, root, socket_arg));
    if !tmux.available() {
        return Err("tmux is required but was not found in PATH".to_string());
    }
    let names: Vec<String> = match requested {
        Some(name) => {
            if cfg.sandbox(&name).is_none() {
                let available: Vec<&str> = cfg.sandboxes.iter().map(|s| s.name.as_str()).collect();
                let available = if available.is_empty() {
                    "none configured".to_string()
                } else {
                    available.join(", ")
                };
                return Err(format!(
                    "unknown sandbox `{}` (available: {})",
                    util::display_safe(&name, false),
                    util::display_safe(&available, false)
                ));
            }
            vec![name]
        }
        None => {
            let mut names: Vec<String> = cfg.sandboxes.iter().map(|s| s.name.clone()).collect();
            names.sort();
            names
        }
    };
    if names.is_empty() {
        // "Nothing to test" is not a pass: a scripted `mx sandbox test && …`
        // must not read an absent profile as verified isolation.
        if json {
            println!("[]");
        } else {
            println!(
                "no [sandboxes.NAME] profiles in {}; nothing was tested",
                util::display_safe(&project_config_path(root).display().to_string(), false)
            );
        }
        return Ok(1);
    }
    let reports: Vec<SandboxReport> = names
        .iter()
        .map(|name| probe_sandbox(root, &cfg, &tmux, name))
        .collect();
    if json {
        let items: Vec<String> = reports.iter().map(SandboxReport::to_json_line).collect();
        println!("[{}]", items.join(","));
    } else {
        for report in &reports {
            print!("{}", report.human());
        }
    }
    let failed = reports.iter().filter(|report| !report.ok()).count();
    if failed > 0 {
        eprintln!("mx: {} of {} sandbox profile(s) failed", failed, reports.len());
    }
    Ok(if failed == 0 { 0 } else { 1 })
}

pub(crate) fn cmd_log(root: &Path, args: &[String]) -> Result<i32, String> {
    let mut lines = 40usize;
    if let Some(pos) = args.iter().position(|a| a == "--lines" || a == "-n") {
        lines = args
            .get(pos + 1)
            .and_then(|v| v.parse().ok())
            .ok_or("--lines needs a number")?;
    }
    let json = args.iter().any(|a| a == "--json");
    let only_path = args.iter().any(|a| a == "--path");
    let Some(path) = log::candidate(root) else {
        return Err(format!(
            "no log: {} does not exist (run mx init)",
            util::display_safe(&project_state_dir(root).display().to_string(), false)
        ));
    };
    if only_path {
        println!("{}", util::display_safe(&path.display().to_string(), false));
        return Ok(0);
    }
    // A project that never hit a problem has no file yet; that is not an
    // error, it is the answer.
    let entries = log::read_tail(&path, lines).unwrap_or_default();
    if json {
        let items: Vec<String> = entries.iter().map(|l| registry::json_string(l)).collect();
        println!(
            "{{\"path\":{},\"lines\":[{}]}}",
            registry::json_string(&path.display().to_string()),
            items.join(",")
        );
        return Ok(0);
    }
    if entries.is_empty() {
        println!(
            "{}  (empty)",
            util::display_safe(&path.display().to_string(), false)
        );
        return Ok(0);
    }
    for line in &entries {
        println!("{}", util::display_safe(line, false));
    }
    Ok(0)
}

pub(crate) fn cmd_doctor(root: &Path, socket_arg: Option<String>) -> Result<i32, String> {
    let mut problems = 0;
    println!(
        "project     {}",
        util::display_safe(&root.display().to_string(), false)
    );
    println!(
        "config      {}",
        util::display_safe(&project_config_path(root).display().to_string(), false)
    );
    let cfg = match Config::load(root) {
        Ok(cfg) => cfg,
        Err(e) => {
            println!("config      invalid: {}", util::display_safe(&e, false));
            return Err(format!(
                "configuration error: {}",
                util::display_safe(&e, false)
            ));
        }
    };
    let tmux = Tmux::new(&socket_for(&cfg, root, socket_arg));
    if tmux.available() {
        println!(
            "tmux        ok{}",
            if tmux.socket.is_empty() {
                String::new()
            } else {
                format!(" (socket {})", util::display_safe(&tmux.socket, false))
            }
        );
    } else {
        println!("tmux        missing");
        problems += 1;
    }
    for h in cfg.enabled_harnesses() {
        let bin = first_token(&h.command);
        let bin = bin.trim().trim_matches('"').trim_matches('\'').to_string();
        let required = h.name == cfg.general.default_harness;
        match which(&bin) {
            Some(path) => println!(
                "harness     {:<8} ok  {}",
                util::display_safe(&h.name, false),
                util::display_safe(&path.display().to_string(), false)
            ),
            None => {
                println!(
                    "harness     {:<8} missing  {} (not installed{})",
                    util::display_safe(&h.name, false),
                    util::display_safe(&h.command, false),
                    if required { ", default harness" } else { "" }
                );
                if required {
                    problems += 1;
                }
            }
        }
        // A harness that is installed but signed out starts a worker that can
        // only ask the user to log in. Report the missing credential file, and
        // never fail doctor for it: the binary is what the launch needs.
        if let Some(check) = crate::harness::HarnessKind::from_name(&h.name).login_check() {
            if check.path.is_file() {
                println!("login       {:<8} ok", util::display_safe(&h.name, false));
            } else {
                println!(
                    "login       {:<8} signed out  {}",
                    util::display_safe(&h.name, false),
                    check.hint
                );
            }
        }
        // Codex stalls on its first shell command when it is launched with an
        // interactive approval policy, and the stall looks like a busy worker.
        // `--no-alt-screen` keeps the scrollback that `capture` and `read`
        // inspect. Warn instead of failing: a user may have a deliberate setup.
        // Aliases such as `codex-fast` are the same UI, so match the kind.
        if !crate::harness::HarnessKind::from_name(&h.name).is_codex() {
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
        // Profile names and commands come from config and are printed several
        // times below; sanitize once so no path can leak an escape.
        let name = util::display_safe(&sandbox.name, false);
        let command = util::display_safe(&sandbox.command, false);
        match which(&sandbox.command) {
            Some(path) => println!(
                "sandbox     {:<8} ok  {}",
                name,
                util::display_safe(&path.display().to_string(), false)
            ),
            None => {
                println!("sandbox     {:<8} missing  {}", name, command);
                problems += 1;
            }
        }
        match sandbox.network {
            NetworkMode::Shared => {}
            NetworkMode::Isolated => {
                if crate::sandbox::network_isolation_available(&sandbox.command) {
                    println!("sandbox     {:<8} network isolation available", name);
                } else {
                    println!(
                        "sandbox     {:<8} network isolation unavailable; this profile will fail to start",
                        name
                    );
                    problems += 1;
                }
            }
            NetworkMode::Filtered if sandbox.allow_domains.is_empty() => {
                // An empty allowlist is `network = false`.
                if crate::sandbox::network_isolation_available(&sandbox.command) {
                    println!(
                        "sandbox     {:<8} network isolation available (empty allowlist)",
                        name
                    );
                } else {
                    println!(
                        "sandbox     {:<8} network isolation unavailable; this profile will fail to start",
                        name
                    );
                    problems += 1;
                }
            }
            NetworkMode::Filtered => {
                println!(
                    "sandbox     {:<8} filtered network: {} allowlisted domain(s)",
                    name,
                    sandbox.allow_domains.len()
                );
                match crate::sandbox::filter_probe() {
                    Ok(()) => println!(
                        "sandbox     {:<8} filter available (ip + nft, CAP_NET_ADMIN)",
                        name
                    ),
                    Err(e) => {
                        println!(
                            "sandbox     {:<8} filter unavailable: {}; this profile will fail to start",
                            name,
                            util::display_safe(&e, false)
                        );
                        problems += 1;
                    }
                }
            }
        }
    }
    let state = project_state_dir(root);
    println!(
        "state       {}",
        util::display_safe(&state.display().to_string(), false)
    );
    let workers = registry::list(root)?;
    // One snapshot instead of one subprocess per worker.
    let live_sessions: std::collections::HashSet<String> =
        tmux.sessions().into_iter().collect();
    let live = workers
        .iter()
        .filter(|a| live_sessions.contains(&*a.session))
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

fn find_agent(root: &Path, name: &str) -> Result<Worker, String> {
    // Exact name first: a file read, not a full listing. Misses fall through
    // to one shared listing that also builds the hint, so a failed lookup
    // parses the registry once instead of twice.
    if let Some(a) = registry::find(root, name)? {
        return Ok(a);
    }
    let known = registry::list(root)?;
    if let Some(a) = known.iter().find(|a| &*a.session == name) {
        return Ok(a.clone());
    }
    let hint = if known.is_empty() {
        "no workers exist yet".to_string()
    } else {
        format!(
            "available: {}",
            known
                .iter()
                .map(|a| crate::util::display_safe(&a.name, false))
                .collect::<Vec<_>>()
                .join(", ")
        )
    };
    Err(format!(
        "unknown agent `{}` ({})",
        crate::util::display_safe(name, false),
        hint
    ))
}

/// Use the socket the worker was created on. After the move to one server per
/// project, older workers still live on the shared default server.
pub(crate) fn worker_tmux(agent: &Worker, _current: &Tmux) -> Tmux {
    worker::tmux_for(agent)
}

fn enter_agent(agent: &Worker, _cfg: &Config, tmux: &Tmux) -> Result<i32, String> {
    let target = worker_tmux(agent, tmux);
    if !target.session_live(&agent.session) {
        return Err(format!(
            "session `{}` is gone (start it again with `mx worker restart {}`)",
            util::display_safe(&agent.session, false),
            util::display_safe(&agent.name, false)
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

#[cfg(test)]
mod install_tests {
    use super::*;
    use crate::help::{HELP, command_help, command_path, help_request, unimplemented_worker_hint};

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

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|a| a.to_string()).collect()
    }

    #[test]
    fn every_help_flag_answers_without_the_generic_index() {
        // Each pair must reach the command's own page: a generic index here
        // is what made agents read mx's source to find out which flags exist.
        let cases: &[(&[&str], &str)] = &[
            (&["worker", "spawn", "--help"], "--mx-tools SPEC"),
            (&["worker", "list", "--help"], "prime_session_file"),
            (&["worker", "inbox", "--help"], "--since CURSOR"),
            (&["worker", "--help"], "mx worker capture NAME"),
            (&["sandbox", "--help"], "[sandboxes.NAME]"),
            (&["spawn", "--help"], "--sandbox"),
            (&["help", "worker", "spawn"], "--harness, -H NAME"),
            (&["help", "sandbox"], "network = false"),
            (&["init", "--help"], "config.toml.invalid"),
            (&["restore", "--help"], "restore_on_start"),
            (&["mcp", "--help"], "spawn_worker"),
            (&["orchestrator-skill", "--help"], "--checklist"),
        ];
        for (args, needle) in cases {
            let args = strings(args);
            let page = if args.first().map(String::as_str) == Some("help") {
                command_help(&command_path(&args[1..])).unwrap_or_else(|| HELP.to_string())
            } else {
                help_request(&args).unwrap_or_else(|| panic!("{args:?} was not answered"))
            };
            assert!(page.contains(needle), "{args:?} lacks {needle}:\n{page}");
        }
    }

    #[test]
    fn help_flags_in_payload_positions_are_left_alone() {
        // A worker name or a message is not a command path: treating these as
        // queries would swallow the user's text instead of sending it.
        for args in [
            strings(&["worker", "send", "reviewer", "--help"]),
            strings(&["worker", "capture", "reviewer", "-h"]),
            strings(&["worker", "spawn", "--name", "x", "--task", "fix --help"]),
        ] {
            assert!(help_request(&args).is_none(), "{args:?} was hijacked");
        }
    }

    #[test]
    fn undocumented_capabilities_name_themselves_as_missing() {
        // inbox and log graduated from gap notes to real subcommands; the
        // remaining gaps still name themselves.
        assert!(unimplemented_worker_hint("purge").contains("not implemented"));
        assert!(unimplemented_worker_hint("log").is_empty());
        assert!(unimplemented_worker_hint("inbox").is_empty());
        // The generic path stays empty: an unknown word should read like a
        // typo, not like a feature promise.
        assert!(unimplemented_worker_hint("bogus").is_empty());
    }
}

