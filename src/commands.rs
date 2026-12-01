//! The user-facing commands behind the dispatch in main.rs; the dispatch
//! stays there and every command lands here, so the file stays reviewable
//! and the policy gates stay visible next to the commands they guard.

use crate::config::{self, Config, NetworkMode};
use crate::dashboard::refresh_statuses;
use crate::help::{FEEDBACK_HELP, OBJECTIVE_HELP};
use crate::inbox;
use crate::lock;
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
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
pub(crate) fn cmd_restore(root: &Path, cfg: &Config) -> Result<i32, String> {
    let restored = worker::restore(root, cfg)?;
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
        return Err("usage: mx install claude|codex|prime|pi|omp|freepi|freebuff|fx|jcode|opencode|unharnessed".to_string());
    };
    if let Some(option) = args.iter().find(|arg| arg.starts_with('-')) {
        return Err(format!(
            "unknown option '{}' for mx install\n\nusage: mx install claude|codex|prime|pi|omp|freepi|freebuff|fx|jcode|opencode|unharnessed",
            util::display_safe(option, false)
        ));
    }
    if let Some(extra) = args.get(1) {
        return Err(format!(
            "unexpected argument '{}' for mx install\n\nusage: mx install claude|codex|prime|pi|omp|freepi|freebuff|fx|jcode|opencode|unharnessed",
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
                println!(
                    "  {}",
                    util::display_safe(&file.display().to_string(), false)
                );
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
                "opencode" => println!(
                    "  restart opencode in this project, then check with `opencode mcp list`"
                ),
                "unharnessed" => println!(
                    "  restart unharnessed in this project, then check with `unharnessed mcp list`"
                ),
                _ => println!("  restart omp in this project, then check with `/tools`"),
            }
            Ok(0)
        }
        Err(e) => Err(e),
    }
}

pub(crate) fn cmd_init(root: &Path) -> Result<i32, String> {
    ensure_dir(&project_state_dir(root)).map_err(|e| format!("cannot create .mx: {}", e))?;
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
            fs::write(&path, config::default_config_text()).map_err(|e| {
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
        fs::write(&path, config::default_config_text()).map_err(|e| {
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
        fs::write(&notes, config::orchestrator_instructions()).map_err(|e| {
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
/// prints a table of objects, each with a `selector`); a `models_column` reads
/// that field from each line of a text table (unharnessed), after dropping
/// `models_skip_lines` header lines.
pub(crate) fn harness_models(harness: &crate::config::Harness) -> Result<Vec<String>, String> {
    if harness.models_command.is_empty() {
        return Ok(harness.models.clone());
    }
    let Some(stdout) = run_models_command(&harness.models_command)? else {
        return Ok(harness.models.clone());
    };
    let models = if !harness.models_json_key.is_empty() {
        json_key_values(&stdout, &harness.models_json_key)
    } else if harness.models_column > 0 {
        table_column(&stdout, harness.models_column, harness.models_skip_lines)
    } else {
        stdout
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
    };
    Ok(if models.is_empty() {
        harness.models.clone()
    } else {
        models
    })
}

/// The `column`-th whitespace-separated field of each line, for harnesses that
/// print a table instead of one name per line. `skip` drops that many leading
/// lines (the header row). A line without such a field is ignored, and a name
/// already collected is not repeated.
fn table_column(text: &str, column: usize, skip: usize) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in text.lines().skip(skip) {
        let Some(value) = column
            .checked_sub(1)
            .and_then(|index| line.split_whitespace().nth(index))
        else {
            continue;
        };
        if !out.iter().any(|seen| seen == value) {
            out.push(value.to_string());
        }
    }
    out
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
        .map_err(|e| format!("cannot run `{}`: {}", util::display_safe(binary, false), e))?;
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

pub(crate) fn cmd_list(root: &Path, cfg: &Config, args: &[String]) -> Result<i32, String> {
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
    // run() already loaded and validated the config; thread it in instead of
    // loading a second time. A hard config error already aborted before we get
    // here, so the listing always has a valid config to refresh against.
    let (warning, _) = refresh_statuses(root, Some(cfg), &mut workers, false);
    if let Some(warning) = warning {
        log::warning("status", &warning);
    }
    if json {
        // Reuse the registry serializer: a hand-written subset silently lost
        // parent/depth/socket and broke worker-to-children messaging. Stream
        // the array straight to stdout instead of building every line first.
        let stdout = std::io::stdout();
        let mut out = std::io::BufWriter::new(stdout.lock());
        write!(out, "[").map_err(|e| e.to_string())?;
        for (i, worker) in workers.iter().enumerate() {
            if i > 0 {
                write!(out, ",").map_err(|e| e.to_string())?;
            }
            write!(out, "{}", registry::to_json_line(worker)).map_err(|e| e.to_string())?;
        }
        writeln!(out, "]").map_err(|e| e.to_string())?;
        out.flush().map_err(|e| e.to_string())?;
        return Ok(0);
    }
    if workers.is_empty() {
        println!("No workers yet. Start one with `mx spawn --name auth --task \"...\"`.");
        return Ok(0);
    }
    println!(
        "{:<22} {:<9} {:<20} {:<7} TASK",
        "NAME", "HARNESS", "STATUS", "AGE"
    );
    for a in &workers {
        let task = a.task.lines().next().unwrap_or("");
        // `status_label` already surfaces an idle worker as `waiting`; the
        // `(idle)` suffix tells a human the wait is derived, not reported.
        let status = if a.idle && &*a.status == "running" {
            format!("{} (idle)", a.status_label())
        } else {
            a.status_label().to_string()
        };
        println!(
            "{:<22} {:<9} {:<20} {:<7} {}",
            util::display_safe(&a.name, false),
            util::display_safe(&a.harness, false),
            util::display_safe(&status, false),
            human_age(a.updated),
            shorten_path(&util::display_safe(task, false), 70)
        );
    }
    Ok(0)
}

/// List the workers below a parent: the calling worker by default, or the one
/// named on the command line. The native extensions use this instead of
/// `mx worker list`, so a `message_children`-only policy does not need the
/// broader `list_workers` capability.
///
/// The walk is `worker::subtree`, the same one the MCP `message_children` tool
/// uses, so both surfaces answer identically at every depth.
pub(crate) fn cmd_children(root: &Path, args: &[String]) -> Result<i32, String> {
    let mut json = false;
    let mut depth: u64 = 1;
    let mut name: Option<String> = None;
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
                        "invalid depth `{}`\n\n  usage: mx worker children [NAME] [--json] [--depth N]",
                        util::display_safe(raw, false)
                    )
                })?;
                if depth == 0 {
                    return Err("--depth must be at least 1".to_string());
                }
                i += 2;
            }
            other if other.starts_with('-') => {
                return Err(format!(
                    "unknown children option `{}`\n\n  usage: mx worker children [NAME] [--json] [--depth N]",
                    util::display_safe(other, false)
                ))
            }
            other => {
                if name.is_some() {
                    return Err(
                        "mx worker children takes one worker name\n\n  usage: mx worker children [NAME] [--json] [--depth N]"
                            .to_string(),
                    );
                }
                // Naming a parent is what makes the read reachable from a
                // human shell: the default stays the caller, the only parent
                // an mx process can infer.
                name = Some(other.to_string());
                i += 1;
            }
        }
    }
    let parent = match name {
        Some(name) => name,
        None => worker::infer_parent(None),
    };
    if parent.trim().is_empty() {
        return Err(
            "mx worker children needs MX_AGENT or MX_WORKER; run it from inside a worker"
                .to_string(),
        );
    }
    // A parent nobody can name is a typo, not an empty tree: an empty list
    // would read as "this worker has no children". One listing answers both
    // questions: `subtree_from` walks the records this call already parsed
    // instead of re-reading the store, so `children` parses the registry once.
    let all = registry::list(root)?;
    if !all.iter().any(|w| &*w.name == parent) {
        return Err(format!(
            "unknown worker `{}`",
            util::display_safe(&parent, false)
        ));
    }
    let mut children = worker::subtree_from(&all, &parent, depth)?;
    let _ = refresh_statuses(root, None, &mut children, false);
    if json {
        let stdout = std::io::stdout();
        let mut out = std::io::BufWriter::new(stdout.lock());
        write!(out, "[").map_err(|e| e.to_string())?;
        for (i, child) in children.iter().enumerate() {
            if i > 0 {
                write!(out, ",").map_err(|e| e.to_string())?;
            }
            write!(out, "{}", registry::to_json_line(child)).map_err(|e| e.to_string())?;
        }
        writeln!(out, "]").map_err(|e| e.to_string())?;
        out.flush().map_err(|e| e.to_string())?;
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

pub(crate) fn cmd_spawn(
    root: &Path,
    cfg: &Config,
    tmux: &Tmux,
    args: &[String],
) -> Result<i32, String> {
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
    // `--approve` records the worker and stops; the harness starts only after
    // `mx worker approve NAME`. The config default applies when neither the
    // flag nor its negation is given.
    let mut approve: Option<bool> = None;
    let mut approve_timeout: Option<u64> = None;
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
            "--approve" => {
                approve = Some(true);
                i += 1;
            }
            "--no-approve" => {
                approve = Some(false);
                i += 1;
            }
            "--approve-timeout" => {
                let raw = args.get(i + 1).ok_or("--approve-timeout needs seconds")?;
                approve_timeout = Some(raw.parse::<u64>().map_err(|_| {
                    format!(
                        "invalid --approve-timeout `{}`: use a whole number of seconds",
                        util::display_safe(raw, false)
                    )
                })?);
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
            memory_mb: None,
            pending: approve.unwrap_or(cfg.general.default_approve),
            approve_timeout_secs: approve_timeout.unwrap_or(0),
        },
    )?;
    for warning in &spawned.warnings {
        log::warning("spawn", warning);
    }
    // A pending worker has no session yet: printing the session line would
    // name something that does not exist and `open` would fail on it.
    if &*spawned.agent.status == "pending" {
        println!(
            "{}  {}  pending approval",
            util::display_safe(&spawned.agent.name, false),
            util::display_safe(&spawned.agent.harness, false)
        );
        println!(
            "  approve with: mx worker approve {}",
            util::display_safe(&spawned.agent.name, false)
        );
        return Ok(0);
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

/// `mx worker approve NAME`: launch a worker recorded by `spawn --approve`.
pub(crate) fn cmd_approve(
    root: &Path,
    cfg: &Config,
    tmux: &Tmux,
    args: &[String],
) -> Result<i32, String> {
    let mut name = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--name" | "-n" => {
                name = Some(args.get(i + 1).ok_or("--name needs a value")?.clone());
                i += 2;
            }
            other if other.starts_with('-') => {
                return Err(format!(
                    "unknown approve option `{}`\n\n  usage: mx worker approve NAME",
                    util::display_safe(other, false)
                ));
            }
            other => {
                if name.is_some() {
                    return Err(format!(
                        "unexpected argument `{}`",
                        util::display_safe(other, false)
                    ));
                }
                name = Some(other.to_string());
                i += 1;
            }
        }
    }
    let name = name.ok_or("approve needs a worker name")?;
    let spawned = worker::approve(root, cfg, tmux, &name)?;
    for warning in &spawned.warnings {
        log::warning("approve", warning);
    }
    println!(
        "{}  {}  {}",
        util::display_safe(&spawned.agent.session, false),
        util::display_safe(&spawned.agent.name, false),
        util::display_safe(&spawned.agent.harness, false)
    );
    Ok(0)
}

/// `mx worker deny NAME [REASON]`: refuse a pending worker. The record stays
/// as `denied` so the request and its reason remain auditable.
pub(crate) fn cmd_deny(root: &Path, args: &[String]) -> Result<i32, String> {
    let mut name = None;
    let mut reason = String::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--name" | "-n" => {
                name = Some(args.get(i + 1).ok_or("--name needs a value")?.clone());
                i += 2;
            }
            "--reason" => {
                reason = args.get(i + 1).ok_or("--reason needs text")?.clone();
                i += 2;
            }
            other if other.starts_with('-') => {
                return Err(format!(
                    "unknown deny option `{}`\n\n  usage: mx worker deny NAME [REASON]",
                    util::display_safe(other, false)
                ));
            }
            other => {
                if name.is_none() {
                    name = Some(other.to_string());
                } else if reason.is_empty() {
                    reason = other.to_string();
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
    let name = name.ok_or("deny needs a worker name")?;
    let worker = worker::deny(root, &name, &reason)?;
    println!(
        "{}  denied{}",
        util::display_safe(&worker.name, false),
        if reason.trim().is_empty() {
            String::new()
        } else {
            format!("  ({})", util::display_safe(reason.trim(), false))
        }
    );
    Ok(0)
}

/// `mx lock acquire|release|status`: the shared N-token semaphore.
///
/// `acquire` is the whole point: it holds the token until it is killed, until
/// `--ttl` passes, or until the command after `--` finishes. A token that is
/// printed and then dropped by process exit would be a lock that is free
/// before the caller starts working.
pub(crate) fn cmd_lock(root: &Path, args: &[String]) -> Result<i32, String> {
    let Some(sub) = args.first() else {
        return Err(
            "usage: mx lock acquire|release|status NAME\n  run `mx lock --help`".to_string(),
        );
    };
    let rest = &args[1..];
    match sub.as_str() {
        "acquire" => cmd_lock_acquire(root, rest),
        "release" => cmd_lock_release(root, rest),
        "status" | "ls" => cmd_lock_status(root, rest),
        other => Err(format!(
            "unknown lock subcommand `{}`\n\n  usage: mx lock acquire|release|status NAME",
            util::display_safe(other, false)
        )),
    }
}

fn cmd_lock_acquire(root: &Path, args: &[String]) -> Result<i32, String> {
    let mut name = None;
    let mut slots = 1usize;
    let mut wait = None;
    let mut ttl = None;
    let mut owner = std::env::var("MX_WORKER").unwrap_or_else(|_| "cli".to_string());
    let mut json = false;
    let mut command: Vec<String> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--" => {
                command = args[i + 1..].to_vec();
                break;
            }
            "--slots" => {
                let raw = args.get(i + 1).ok_or("--slots needs a number")?;
                slots = raw
                    .parse()
                    .map_err(|_| format!("invalid --slots `{}`", util::display_safe(raw, false)))?;
                i += 2;
            }
            "--wait" => {
                let raw = args.get(i + 1).ok_or("--wait needs a duration")?;
                wait = Some(lock::parse_duration(raw).ok_or_else(|| {
                    format!("invalid --wait `{}`", util::display_safe(raw, false))
                })?);
                i += 2;
            }
            "--ttl" => {
                let raw = args.get(i + 1).ok_or("--ttl needs a duration")?;
                ttl = Some(lock::parse_duration(raw).ok_or_else(|| {
                    format!("invalid --ttl `{}`", util::display_safe(raw, false))
                })?);
                i += 2;
            }
            "--owner" => {
                owner = args.get(i + 1).ok_or("--owner needs a name")?.clone();
                i += 2;
            }
            "--json" => {
                json = true;
                i += 1;
            }
            other if other.starts_with('-') => {
                return Err(format!(
                    "unknown lock option `{}`\n\n  usage: mx lock acquire NAME [--slots N] [--ttl D] [--wait D] [--owner NAME] [--json] [-- CMD]",
                    util::display_safe(other, false)
                ));
            }
            other => {
                if name.is_some() {
                    return Err(format!(
                        "unexpected argument `{}`",
                        util::display_safe(other, false)
                    ));
                }
                name = Some(other.to_string());
                i += 1;
            }
        }
    }
    let name = name.ok_or("lock acquire needs a name")?;
    let token = lock::acquire(root, &name, slots, wait, &owner)?;
    let id = token.id();
    if json {
        println!(
            "{{\"lock\":{},\"token\":{},\"slot\":{}}}",
            crate::registry::json_string(&name),
            crate::registry::json_string(&id),
            token.slot
        );
    } else {
        println!("{}  slot {}", id, token.slot);
    }
    if !command.is_empty() {
        let program = command.remove(0);
        let status = std::process::Command::new(&program).args(&command).status();
        drop(token);
        return Ok(match status {
            Ok(status) => status.code().unwrap_or(1),
            Err(e) => {
                return Err(format!(
                    "cannot run `{}`: {}",
                    util::display_safe(&program, false),
                    e
                ))
            }
        });
    }
    match ttl {
        // The holder decides when it has held long enough; nobody else can.
        Some(ttl) => lock::hold(token, ttl),
        None => {
            if !json {
                println!("holding; kill this process to release");
            }
            loop {
                std::thread::sleep(std::time::Duration::from_secs(3600));
            }
        }
    }
    Ok(0)
}

fn cmd_lock_release(root: &Path, args: &[String]) -> Result<i32, String> {
    let mut name = None;
    let mut token = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--token" => {
                token = Some(args.get(i + 1).ok_or("--token needs an id")?.clone());
                i += 2;
            }
            other if other.starts_with('-') => {
                return Err(format!(
                    "unknown lock option `{}`\n\n  usage: mx lock release NAME --token ID",
                    util::display_safe(other, false)
                ));
            }
            other => {
                if name.is_some() {
                    return Err(format!(
                        "unexpected argument `{}`",
                        util::display_safe(other, false)
                    ));
                }
                name = Some(other.to_string());
                i += 1;
            }
        }
    }
    let name = name.ok_or("lock release needs a name")?;
    let token = token.ok_or("lock release needs --token ID (printed by acquire)")?;
    lock::release(root, &name, token)?;
    Ok(0)
}

fn cmd_lock_status(root: &Path, args: &[String]) -> Result<i32, String> {
    let mut name = None;
    let mut json = false;
    for arg in args {
        match arg.as_str() {
            "--json" => json = true,
            other if other.starts_with('-') => {
                return Err(format!(
                    "unknown lock option `{}`\n\n  usage: mx lock status NAME [--json]",
                    util::display_safe(other, false)
                ));
            }
            other if name.is_none() => name = Some(other.to_string()),
            other => {
                return Err(format!(
                    "unexpected argument `{}`",
                    util::display_safe(other, false)
                ))
            }
        }
    }
    let name = name.ok_or("lock status needs a name")?;
    let status = lock::status(root, &name)?;
    if json {
        let held: Vec<String> = status
            .held
            .iter()
            .map(|h| {
                format!(
                    "{{\"slot\":{},\"owner\":{},\"pid\":{},\"age_secs\":{}}}",
                    h.slot,
                    crate::registry::json_string(&h.owner),
                    h.pid,
                    h.age_secs
                )
            })
            .collect();
        let waiting: Vec<String> = status
            .waiting
            .iter()
            .map(|w| {
                format!(
                    "{{\"pid\":{},\"seq\":{},\"age_secs\":{}}}",
                    w.pid, w.seq, w.age_secs
                )
            })
            .collect();
        println!(
            "{{\"lock\":{},\"slots\":{},\"held\":[{}],\"waiting\":[{}]}}",
            crate::registry::json_string(&status.name),
            status.slots,
            held.join(","),
            waiting.join(",")
        );
        return Ok(0);
    }
    println!(
        "{}  {} token(s), {} held, {} waiting",
        util::display_safe(&status.name, false),
        status.slots,
        status.held.len(),
        status.waiting.len()
    );
    for holder in &status.held {
        println!(
            "  slot {}  held by {} (pid {}) for {}s",
            holder.slot,
            util::display_safe(&holder.owner, false),
            holder.pid,
            holder.age_secs
        );
    }
    for waiter in &status.waiting {
        println!(
            "  waiting  pid {}  ticket {}  {}s",
            waiter.pid, waiter.seq, waiter.age_secs
        );
    }
    Ok(0)
}

/// Start several workers from one JSON specification.
///
/// The file is the same shape the MCP `spawn_team` tool takes, so a spec a
/// harness writes can be replayed by hand, and a spec debugged by hand can be
/// handed to a harness unchanged.
pub(crate) fn cmd_spawn_team(
    root: &Path,
    cfg: &Config,
    tmux: &Tmux,
    args: &[String],
) -> Result<i32, String> {
    enforce_worker_policy_for(
        root,
        "spawn-team",
        args,
        std::env::var("MX_PARENT").ok().as_deref(),
    )?;
    let mut file = None;
    let mut open = false;
    // Streaming overrides: each is optional, and an absent one leaves the
    // spec's own value (or no budget at all) in place.
    let mut max_in_flight: Option<usize> = None;
    let mut memory_budget: Option<u64> = None;
    let mut settle_secs: Option<u64> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--open" => {
                open = true;
                i += 1;
            }
            // `--max-in-flight N` and `--memory-budget MB` are the two knobs
            // the wave script had and mx lacked: at most N members at once,
            // and only while their declared memory fits in MB.
            "--max-in-flight" => {
                let raw = args
                    .get(i + 1)
                    .ok_or("--max-in-flight needs a number of members")?;
                max_in_flight = Some(raw.parse::<usize>().map_err(|_| {
                    format!(
                        "invalid --max-in-flight `{}`: use a whole number of members",
                        util::display_safe(raw, false)
                    )
                })?);
                i += 2;
            }
            "--memory-budget" => {
                let raw = args
                    .get(i + 1)
                    .ok_or("--memory-budget needs a number of megabytes")?;
                memory_budget = Some(raw.parse::<u64>().map_err(|_| {
                    format!(
                        "invalid --memory-budget `{}`: use a whole number of megabytes",
                        util::display_safe(raw, false)
                    )
                })?);
                i += 2;
            }
            "--stream-timeout" => {
                let raw = args
                    .get(i + 1)
                    .ok_or("--stream-timeout needs a number of seconds")?;
                settle_secs = Some(raw.parse::<u64>().map_err(|_| {
                    format!(
                        "invalid --stream-timeout `{}`: use a whole number of seconds",
                        util::display_safe(raw, false)
                    )
                })?);
                i += 2;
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
                    "unknown spawn-team option `{}`\n\n  usage: mx worker spawn-team --file SPEC.json [--open] [--max-in-flight N] [--memory-budget MB] [--stream-timeout SECS]\n  run `mx worker spawn-team --help` for the spec shape",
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
    // A flag beats the spec, and a spec that names no budget at all keeps the
    // old behaviour: every member starts at once. The budget is copied out
    // before `requests` consumes the spec.
    let spec_budget = spec.budget;
    let budget = worker::StreamBudget {
        max_in_flight: max_in_flight.or(spec_budget.max_in_flight),
        memory_mb: memory_budget.or(spec_budget.memory_mb),
        settle_secs: settle_secs.unwrap_or(spec_budget.settle_secs),
    };
    let requests = spec.requests(parent, &cfg.general.default_harness);
    let team = worker::spawn_team(root, cfg, tmux, requests, budget)?;
    println!("{}", team.to_json());
    for spawned in &team.created {
        for warning in &spawned.warnings {
            log::warning(
                &format!(
                    "spawn-team {}",
                    util::display_safe(&spawned.agent.name, false)
                ),
                warning,
            );
        }
    }
    if open {
        if let Some(first) = team.created.first() {
            enter_agent(&first.agent, cfg, tmux)?;
        }
    }
    // A deferred member is a partial team, not a success: the caller asked for
    // a whole batch and the budget stopped it early. The report says which
    // ones never started, and this says why on stderr as well.
    if !team.deferred.is_empty() {
        log::warning(
            "spawn-team",
            &format!(
                "streaming stopped before {} of {} members started (settle timeout): {}",
                team.deferred.len(),
                team.created.len() + team.failed.len() + team.deferred.len(),
                team.deferred.join(", ")
            ),
        );
    }
    // A batch where nothing started is a failure even though the report was
    // produced: an orchestrator parsing the exit code must not read a
    // team of zero as success.
    if team.created.is_empty() || !team.deferred.is_empty() {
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

/// The worker this CLI process belongs to, for scoping a channel read.
///
/// `worker::caller_identity` is authoritative but deliberately drops the
/// environment when the process owns a terminal: a human shell must never be
/// read as the worker whose name happens to be exported there. That is right
/// for a person and wrong for a test harness driving the real binary, so
/// MX_AGENT/MX_WORKER decides when the pane did not. A stale name no record
/// owns is dropped by `readable_workers`, which leaves that caller
/// unrestricted.
fn inbox_caller(root: &Path) -> Option<String> {
    caller_name(root).or_else(env_agent)
}

/// The workers whose channel `caller` may read: itself and its whole subtree.
///
/// `read_worker` used to reach any record, so a child could read a sibling's
/// message log and `--all` listed every outbox in the project. A worker's
/// business is its own reports and its descendants'; the orchestrator, and a
/// caller no record owns, keep reading everything, which is what every build
/// before this one did. `None` means unrestricted.
///
/// One helper for the three channel readers - `mx worker inbox`, `mx worker
/// messages` and the MCP `read_worker` tool - so the CLI and the tool cannot
/// disagree about which workers a caller may read. The caller is a parameter
/// rather than something this reads from the environment: the MCP server is
/// started with `--self` precisely because a harness need not forward the
/// worker environment to it, so an env-only helper would silently stop
/// scoping the tool.
///
/// The registry is listed here because the scope needs its size to bound the
/// walk: `worker::subtree` follows parent links one hop at a time and a broken
/// or cyclic chain would otherwise spin, and no chain can be longer than the
/// records it is drawn from.
pub(crate) fn readable_workers(
    root: &Path,
    caller: &str,
) -> Result<Option<HashSet<String>>, String> {
    let all = registry::list(root)?;
    readable_workers_from(&all, caller)
}

/// [`readable_workers`] over a registry listing the caller already parsed.
///
/// `mx worker inbox --all` needs the records twice: once to decide what the
/// caller may read and once to drain each channel. Handing the snapshot in
/// keeps that to the single parse [`readable_workers`] does, instead of the
/// three a `--all` invocation used to make (`readable_workers`, `subtree`,
/// then the drain loop).
pub(crate) fn readable_workers_from(
    all: &[Worker],
    caller: &str,
) -> Result<Option<HashSet<String>>, String> {
    let caller = caller.trim();
    if caller.is_empty() || !all.iter().any(|w| &*w.name == caller) {
        return Ok(None);
    }
    // The snapshot is the caller's, so the walk below never re-lists the
    // registry: it must not sit inside the per-worker loop of `--all` either.
    let mut allowed: HashSet<String> = worker::subtree_from(all, caller, all.len() as u64)?
        .into_iter()
        .map(|w| w.name.into())
        .collect();
    allowed.insert(caller.to_string());
    Ok(Some(allowed))
}

/// The refusal for a channel read outside the caller's subtree. It names the
/// worker that was asked for and what the caller may actually read, because a
/// bare "denied" leaves a parent guessing which of its names are in range.
pub(crate) fn outside_channel_scope(name: &str, allowed: &HashSet<String>) -> String {
    const SHOWN: usize = 8;
    let mut names: Vec<&str> = allowed.iter().map(String::as_str).collect();
    names.sort_unstable();
    let mut list: Vec<String> = names
        .iter()
        .take(SHOWN)
        .map(|n| util::display_safe(n, false))
        .collect();
    let rest = names.len().saturating_sub(SHOWN);
    if rest > 0 {
        list.push(format!("…, {} more", rest));
    }
    // The caller is always in its own set, so the list is never empty; the
    // fallback keeps the sentence readable if that ever stops being true.
    let readable = if list.is_empty() {
        "nothing".to_string()
    } else {
        list.join(", ")
    };
    format!(
        "worker `{}` is outside your subtree; you may read: {}",
        util::display_safe(name, false),
        readable
    )
}

/// The orchestrator (no identity) is never restricted, and records without a
/// policy keep the historical unrestricted behaviour. A restricted worker is
/// checked against its record, never its `MX_TOOLS`, and a pane whose record
/// was deleted is restricted to nothing.
/// Gate `mx objective`. Reading the shared goal is always allowed: the
/// document is world-readable inside `.mx` and the brief already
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
    // Reading a status is not writing one: `mx worker status` and
    // `mx worker status NAME` look at a record and change nothing, so the
    // set_worker_status policy must not gate them. Only the two forms that
    // name a state write.
    if matches!(sub, "status") && !status_is_write(args) {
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

/// The name a status write targets, for `set_worker_status:self`.
///
/// Only the write forms reach here — `status_is_write` exempted the read forms
/// above — so a single argument is always the self-write shorthand and has no
/// target.
fn status_target(args: &[String]) -> Option<&str> {
    match (args.first(), args.get(1)) {
        (Some(name), Some(_)) => Some(name.as_str()),
        _ => None,
    }
}

/// True when this `mx worker status` invocation writes a record: a second
/// argument (`NAME STATE`), or a lone state word from inside a worker (the
/// self-write shorthand). Everything else — no argument, or one argument that
/// is not a state — is a read.
fn status_is_write(args: &[String]) -> bool {
    const STATES: &[&str] = &["running", "waiting", "done", "error", "paused", "killed"];
    match args.first() {
        Some(_) if args.len() > 1 => true,
        Some(single) => STATES.contains(&single.as_str()) && env_agent().is_some(),
        None => false,
    }
}

pub(crate) fn cmd_open(root: &Path, tmux: &Tmux, args: &[String]) -> Result<i32, String> {
    let name = args.first().ok_or("mx open needs a worker name")?;
    let agent = find_agent(root, name)?;
    let cfg = Config::load(root)?;
    enter_agent(&agent, &cfg, tmux)
}

pub(crate) fn cmd_send(root: &Path, args: &[String]) -> Result<i32, String> {
    let name = args.first().ok_or("mx send needs a worker name")?;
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
    worker::send_as(root, &agent.name, &from, &text)?;
    Ok(0)
}

/// Is `arg` the name of a worker in the registry?
///
/// `registry::find` answers this with one direct read and, on the common miss,
/// a full listing, so a command that has to tell several option-looking
/// arguments apart from worker names paid that per argument. The listing is
/// taken once, on the first question, and kept for the rest of the command.
///
/// The derived file stem counts as a match, exactly as `find` tries
/// `<file_stem(name)>.json` before it scans: a record stays reachable by the
/// name its file carries as well as by the name inside it.
fn named_in(listed: &mut Option<Vec<Worker>>, root: &Path, arg: &str) -> bool {
    let all = listed.get_or_insert_with(|| registry::list(root).unwrap_or_default());
    all.iter()
        .any(|w| &*w.name == arg || registry::file_stem(&w.name) == arg)
}

pub(crate) fn cmd_capture(root: &Path, _tmux: &Tmux, args: &[String]) -> Result<i32, String> {
    // Options anywhere, the first remaining argument is the name: taking
    // `args[0]` made `mx capture --lines 100 NAME` read `--lines` as the
    // worker. A name may itself start with a dash (spawn accepts them), so an
    // option-looking argument is only rejected when no record carries it.
    // One listing, taken only if a dash-looking argument has to be checked (see
    // `named_in`): `capture NAME` still parses the store once, in `find_agent`.
    let mut listed: Option<Vec<Worker>> = None;
    let mut lines = 80usize;
    let mut json = false;
    let mut name: Option<&String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => {
                json = true;
                i += 1;
            }
            "--lines" | "-n" => {
                lines = args
                    .get(i + 1)
                    .and_then(|v| v.parse().ok())
                    .ok_or("--lines needs a number")?;
                i += 2;
            }
            other if other.starts_with('-') && !named_in(&mut listed, root, &args[i]) => {
                return Err(format!(
                    "unknown capture option `{}`\n\n  usage: mx worker capture NAME [--lines N] [--json]",
                    util::display_safe(other, false)
                ));
            }
            _ => {
                if name.is_some() {
                    return Err("mx capture takes one worker name".to_string());
                }
                name = Some(&args[i]);
                i += 1;
            }
        }
    }
    let name = name.ok_or("mx capture needs a worker name")?;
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
    // Sanitize into one buffer and trim the blank edges in place: the old
    // `lines().collect()` + repeated `Vec::remove(0)` reallocated and shifted
    // the whole vector once per leading blank line.
    let mut clean = sanitize_terminal_text(&raw);
    if !json {
        trim_blank_edges(&mut clean);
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

/// Drop leading and trailing blank lines in place, on one buffer.
///
/// Leading blanks are cut with a single `drain`, then the trailing blanks are
/// popped by shrinking the `String` to the end of its last non-blank line. The
/// old version collected a `Vec<&str>` and `remove(0)`d once per leading blank
/// line, shifting the whole tail on every iteration.
fn trim_blank_edges(text: &mut String) {
    let mut start = 0usize;
    for line in text.split('\n') {
        if !line.trim().is_empty() {
            break;
        }
        start += line.len() + 1;
    }
    // A buffer that is nothing but blanks has no trailing newline to account
    // for: `start` can be one past the end.
    text.drain(..start.min(text.len()));
    // Walk back over the trailing blank lines. `split` yields a final empty
    // piece for a trailing newline, so the newline after the last kept line is
    // removed with the blank line that follows it. That empty piece makes
    // `line_start == end`, which must consume the newline or the loop would
    // never shrink.
    let mut end = text.len();
    while end > 0 {
        let line_start = text[..end].rfind('\n').map(|p| p + 1).unwrap_or(0);
        if line_start == end {
            end -= 1;
            continue;
        }
        if !text[line_start..end].trim().is_empty() {
            break;
        }
        end = line_start;
    }
    text.truncate(end);
}

/// Which channel a [`cmd_channel`] read drains. The inbox and messages
/// surfaces are byte-for-byte identical apart from the labels in their
/// diagnostics and the reader they call, so the difference is captured here.
#[derive(Clone, Copy)]
enum Channel {
    Inbox,
    Messages,
}

impl Channel {
    /// Word used in usage lines and diagnostics: "inbox" or "messages".
    fn label(self) -> &'static str {
        match self {
            Channel::Inbox => "inbox",
            Channel::Messages => "messages",
        }
    }

    /// Whether this worker has anything to read at all.
    fn has(self, root: &Path, worker: &Worker) -> bool {
        match self {
            Channel::Inbox => inbox::has_outbox(worker),
            Channel::Messages => messages::has_log(root, &worker.name),
        }
    }

    /// Drain the channel since the cursor.
    fn read(
        self,
        root: &Path,
        worker: &Worker,
        options: &inbox::Options,
    ) -> Result<inbox::Outcome, String> {
        match self {
            Channel::Inbox => inbox::read(root, worker, options),
            Channel::Messages => messages::read(root, worker, options),
        }
    }
}

/// Shared body of `mx worker inbox` and `mx worker messages`: read a JSONL
/// channel a worker writes from inside its sandbox, advancing a persisted
/// cursor so messages are read exactly once. Pull-only and read-only: the
/// channel itself is never modified. `channel` selects the outbox or the
/// message log; every label in the output derives from it.
fn cmd_channel(channel: Channel, root: &Path, args: &[String]) -> Result<i32, String> {
    let label = channel.label();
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
                    "unknown {} option `{}`\n\nusage: mx worker {} [NAME] [--all] [--json] [--since CURSOR] [--reset]",
                    label,
                    util::display_safe(other, false),
                    label
                ))
            }
            other => {
                if name.is_some() {
                    return Err(format!("mx worker {} takes one worker name", label));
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
        return Err(format!(
            "mx worker {} takes a name or --all, not both",
            label
        ));
    }
    if since.is_some() && reset {
        return Err("--since and --reset both choose a starting point; use one".to_string());
    }
    // Every channel read below is bounded by the caller's subtree: a worker's
    // reports are its own and its descendants', never a sibling's. `None` is
    // the orchestrator, or a caller no record owns, and stays unrestricted.
    // One parse of the registry serves the whole command: the scope below and
    // every worker the `--all` loop drains read this snapshot, so a many-worker
    // project no longer re-parses the store once per worker.
    let workers = registry::list(root)?;
    let caller = inbox_caller(root);
    let scope = readable_workers_from(&workers, caller.as_deref().unwrap_or_default())?;
    if all {
        // Drain and print one worker at a time: the whole `--all` report used
        // to be accumulated in memory before a single byte was written, so a
        // project with many workers held every channel at once.
        let stdout = std::io::stdout();
        let mut out = std::io::BufWriter::new(stdout.lock());
        if json {
            write!(out, "{{\"workers\":{{").map_err(|e| e.to_string())?;
        }
        let mut first = true;
        for worker in &workers {
            // Out of scope first: a worker whose channel this caller may not
            // read is not even stat'ed, let alone drained.
            if scope
                .as_ref()
                .is_some_and(|allowed| !allowed.contains(&*worker.name))
            {
                continue;
            }
            // Only workers that actually have a channel appear in the dict.
            if !channel.has(root, worker) {
                continue;
            }
            let outcome = channel.read(root, worker, &options)?;
            for warning in &outcome.warnings {
                log::warning(label, warning);
            }
            if json {
                if !first {
                    write!(out, ",").map_err(|e| e.to_string())?;
                }
                first = false;
                write!(
                    out,
                    "{}:{{\"cursor\":{},\"lines\":{},\"skipped\":{}}}",
                    registry::json_string(&worker.name),
                    outcome
                        .cursor
                        .as_ref()
                        .map(|c| registry::json_string(c))
                        .unwrap_or_else(|| "null".to_string()),
                    outcome.lines_json(),
                    outcome.skipped
                )
                .map_err(|e| e.to_string())?;
            } else {
                print_inbox_lines(&worker.name, &outcome, &mut out);
            }
        }
        if json {
            writeln!(out, "}}}}").map_err(|e| e.to_string())?;
        }
        out.flush().map_err(|e| e.to_string())?;
        return Ok(0);
    }
    let name = match name {
        Some(name) => name,
        // Inside a worker the natural default is its own channel: the CLI is
        // how a worker reads back what it reported, and requiring a name it
        // already carries in MX_AGENT was a papercut.
        None => {
            caller.ok_or_else(|| format!("mx worker {} needs a worker name or --all", label))?
        }
    };
    // Same snapshot the scope above used: a single-worker read must not
    // re-parse the registry it already holds.
    let worker = workers
        .iter()
        .find(|w| &*w.name == name)
        .cloned()
        .ok_or_else(|| format!("unknown worker '{}'", util::display_safe(&name, false)))?;
    if let Some(allowed) = &scope {
        if !allowed.contains(&*worker.name) {
            return Err(outside_channel_scope(&worker.name, allowed));
        }
    }
    let outcome = channel.read(root, &worker, &options)?;
    for warning in &outcome.warnings {
        log::warning(label, warning);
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
            let empty = match channel {
                Channel::Inbox => "no OUTBOX.jsonl yet",
                Channel::Messages => "no messages yet",
            };
            println!(
                "{}: {} ({})",
                util::display_safe(&worker.name, false),
                empty,
                util::display_safe(&outcome.path.display().to_string(), false)
            );
        }
    }
    Ok(0)
}

/// `mx worker inbox`: read the JSONL outbox a worker writes from inside its
/// sandbox, advancing a persisted cursor so messages are read exactly once.
/// Pull-only and read-only: the outbox itself is never modified.
pub(crate) fn cmd_inbox(root: &Path, args: &[String]) -> Result<i32, String> {
    cmd_channel(Channel::Inbox, root, args)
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
    cmd_channel(Channel::Messages, root, args)
}

/// `mx worker broadcast`: one message to every live worker of a scope, with
/// the same exclusion rule as the MCP tool (the caller and its ancestors are
/// never targets) and the same report.
pub(crate) fn cmd_broadcast(root: &Path, args: &[String]) -> Result<i32, String> {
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
            return Err("mx worker broadcast needs --objective NAME or --parent NAME".to_string());
        }
    };
    // The plain CLI knows no caller identity outside a worker; the same
    // broadcast from inside a worker excludes the caller chain.
    let caller = caller_name(root).unwrap_or_default();
    let result = worker::broadcast(root, &caller, &scope, &text)?;
    // Names and failure reasons come from records and tmux, so both go
    // through the display sanitizer like every other record print.
    let delivered = if result.delivered.is_empty() {
        "none".to_string()
    } else {
        util::display_safe(&result.delivered.join(", "), false)
    };
    let failed = if result.failed.is_empty() {
        "none".to_string()
    } else {
        util::display_safe(&result.failed.join("; "), false)
    };
    println!("Delivered to: {}. Failed: {}.", delivered, failed);
    if result.delivered.is_empty() {
        return Ok(1);
    }
    Ok(0)
}

/// The usage of `mx worker status`, printed for the shapes that are still
/// ambiguous: no argument from the orchestrator, or an option in a positional
/// slot.
const STATUS_USAGE: &str = "usage: mx worker status NAME (read) | mx worker status NAME STATE (write) | inside a worker: mx worker status [STATE]";

/// Print one worker's state, its harness, and — when something is wrong — the
/// liveness the record already carries. Refreshing that one record first is
/// what makes the line true in a fresh process instead of `unknown`.
fn print_status(root: &Path, name: &str) -> Result<i32, String> {
    let record = registry::find(root, name)?
        .ok_or_else(|| format!("unknown worker `{}`", util::display_safe(name, false)))?;
    let mut workers = [record];
    // The same config `list` reads: a Prime harness's real state lives in the
    // daemon roster, and a broken config must not hide the record.
    let cfg = Config::load(root).ok();
    let _ = refresh_statuses(root, cfg.as_ref(), &mut workers, false);
    let worker = &workers[0];
    let mut line = format!(
        "{} {} ({} old), harness {}",
        util::display_safe(&worker.name, false),
        util::display_safe(worker.status_label(), false),
        human_age(worker.updated),
        util::display_safe(&worker.harness, false)
    );
    // `ok` is the quiet case and says nothing: a healthy worker must not read
    // like a warning. The health is the only thing that tells a wedged harness
    // (status still `running`) from a working one.
    match &worker.health {
        worker::Health::Ok => {}
        worker::Health::Stalled => match worker.last_output_secs {
            Some(secs) => line.push_str(&format!(", health stalled (no output for {secs}s)")),
            None => line.push_str(", health stalled"),
        },
        worker::Health::Error(reason) => line.push_str(&format!(
            ", health error ({})",
            util::display_safe(reason, false)
        )),
        worker::Health::Unknown => line.push_str(", health unknown"),
    }
    println!("{line}");
    Ok(0)
}

/// `mx worker status NAME STATE` writes; `mx worker status NAME` reads.
///
/// One positional argument is ambiguous on purpose: from inside a worker a
/// state word is the self-write shorthand (`mx worker status done`), so a
/// worker literally named `done` cannot be read with one argument — the price
/// of the shorthand is `mx worker list --json` for that case.
pub(crate) fn cmd_status(root: &Path, args: &[String]) -> Result<i32, String> {
    const STATES: &[&str] = &["running", "waiting", "done", "error", "paused", "killed"];
    // An option in a positional slot is a usage mistake, not a status value:
    // `mx worker status NAME --json` used to reach `set_status` and come back
    // as "invalid status `--json`", which reads as if the flag had been
    // understood and only its value was wrong. Say what the flag is instead.
    // A worker name may itself start with dashes - spawn accepts them and
    // `kill` supports them on purpose - so an option-looking argument is only
    // rejected when no record carries that exact name.
    // The listing behind `named_in` is taken only when an option-looking
    // argument actually appears, so the common `status NAME` reads it once.
    let mut listed: Option<Vec<Worker>> = None;
    if let Some(flag) = args.iter().find(|arg| {
        arg.starts_with('-') && arg.len() > 1 && !named_in(&mut listed, root, arg.as_str())
    }) {
        return Err(format!(
            "`{}` is an option, not a worker name or a status\n\n{}",
            util::display_safe(flag, false),
            STATUS_USAGE
        ));
    }
    let env_agent = env_agent();
    let write = match (args.first(), args.get(1), env_agent.as_deref()) {
        (Some(a), Some(s), _) => Some((a.clone(), s.clone())),
        (Some(s), None, Some(a)) if STATES.contains(&s.as_str()) => {
            Some((a.to_string(), s.clone()))
        }
        _ => None,
    };
    let (name, status) = match write {
        Some(write) => write,
        None => match args.len() {
            // Inside a worker the natural default is its own record, the same
            // way `inbox` defaults to its own outbox.
            0 => match env_agent.as_deref() {
                Some(agent) => return print_status(root, agent),
                None => return Err(STATUS_USAGE.to_string()),
            },
            1 => return print_status(root, &args[0]),
            _ => return Err(STATUS_USAGE.to_string()),
        },
    };
    let agent = worker::set_status(root, &name, &status)?;
    println!(
        "{} {}",
        util::display_safe(&agent.name, false),
        util::display_safe(&agent.status, false)
    );
    Ok(0)
}

/// The `ok` value carried by `--ok=` / `--fail=`: only `true` and `false`
/// (any case), and `--fail` is the negation of its value.
///
/// A bad value is refused by name. Falling through to "unknown option" would
/// blame the flag for a value the caller got wrong.
fn submit_ok_value(arg: &str, flag: &str) -> Result<bool, String> {
    const USAGE: &str = "usage: mx worker submit-result [--ok|--fail] [--summary TEXT] [--files A,B] [--blocked TEXT] [--artifact PATH] [--stdin] [NAME]";
    let value = &arg[flag.len() + 1..];
    let value = if value.eq_ignore_ascii_case("true") {
        true
    } else if value.eq_ignore_ascii_case("false") {
        false
    } else {
        return Err(format!(
            "`{}` takes true or false, not `{}`\n\n{USAGE}",
            flag,
            util::display_safe(value, false)
        ));
    };
    Ok(if flag == "--fail" { !value } else { value })
}

/// A pointer is trimmed, must not be empty, and must stay a pointer.
///
/// The length cap is what keeps a prose body out of the channel: past it the
/// caller wrote the report into the line instead of into a file.
fn check_artifact(value: &str) -> Result<String, String> {
    let value = value.trim();
    if value.is_empty() {
        return Err("--artifact needs a path".to_string());
    }
    if value.len() > inbox::MAX_ARTIFACT {
        return Err(format!(
            "--artifact path is longer than {} bytes: {}",
            inbox::MAX_ARTIFACT,
            util::display_safe(value, false)
        ));
    }
    Ok(value.to_string())
}

/// `mx worker submit-result`: record a structured result and set the status.
///
/// Two writes, in this order: the outbox line first, then the status. A
/// status without a line would make `wait_workers` return a worker whose
/// result a parent can never read.
pub(crate) fn cmd_submit_result(root: &Path, args: &[String]) -> Result<i32, String> {
    const USAGE: &str = "usage: mx worker submit-result [--ok|--fail] [--summary TEXT] [--files A,B] [--blocked TEXT] [--artifact PATH] [--stdin] [NAME]";
    let mut name: Option<String> = None;
    let mut ok = true;
    let mut summary: Option<String> = None;
    let mut files: Vec<String> = Vec::new();
    let mut artifact: Vec<String> = Vec::new();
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
            // The boolean form: a harness that always passes the flag spells
            // "this went fine" as `--fail=false`. Rejecting it as an unknown
            // option blamed the flag for a value it never saw.
            other if other.starts_with("--fail=") => {
                ok = submit_ok_value(other, "--fail")?;
                i += 1;
            }
            other if other.starts_with("--ok=") => {
                ok = submit_ok_value(other, "--ok")?;
                i += 1;
            }
            "--stdin" => {
                from_stdin = true;
                i += 1;
            }
            "--summary" => {
                summary = Some(args.get(i + 1).ok_or("--summary needs text")?.to_string());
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
            "--artifact" => {
                let value = args.get(i + 1).ok_or("--artifact needs a path")?;
                artifact.push(check_artifact(value)?);
                i += 2;
            }
            other if other.starts_with("--artifact=") => {
                artifact.push(check_artifact(&other["--artifact=".len()..])?);
                i += 1;
            }
            other if other.starts_with('-') => {
                return Err(format!(
                    "unknown submit-result option `{}`\n\n{}",
                    util::display_safe(other, false),
                    USAGE
                ))
            }
            other => {
                if name.is_some() {
                    // The name is the target, and inside a worker it is
                    // already known: a second positional is almost always a
                    // caller that did not know it should pass none at all.
                    return Err(format!(
                        "mx worker submit-result takes at most one worker name, not two; from inside a worker pass none — MX_AGENT/MX_WORKER names the caller\n\n{USAGE}"
                    ));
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
        artifact: &artifact,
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
    // `report` stays ungated on purpose: a worker with no mx tools must still
    // be able to say that its harness is broken. Deleting from the same box is
    // the opposite: it is one machine-wide file shared by every project, so
    // only the session that owns the box may rewrite it.
    if sub == "prune" && caller_name(root).is_some() {
        return Err(
            "only the orchestrator prunes the feedback box; a worker reports with `mx feedback report`"
                .to_string(),
        );
    }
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
                let stdout = std::io::stdout();
                let mut out = std::io::BufWriter::new(stdout.lock());
                write!(out, "[").map_err(|e| e.to_string())?;
                for (i, entry) in entries.iter().enumerate() {
                    if i > 0 {
                        write!(out, ",").map_err(|e| e.to_string())?;
                    }
                    write!(out, "{}", entry.to_json_line()).map_err(|e| e.to_string())?;
                }
                writeln!(out, "]").map_err(|e| e.to_string())?;
                out.flush().map_err(|e| e.to_string())?;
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
        "prune" => cmd_feedback_prune(tail),
        other => Err(format!(
            "unknown feedback subcommand `{other}`\n\n  mx feedback report|list|prune|path"
        )),
    }
}

/// `mx feedback prune [--before DATE] [--worker NAME] [--dry-run] [--json]`.
///
/// The box is append-only by design and machine-wide, so it only grows: a
/// report that has been dealt with has no way out except a hand-edited file.
/// A prune is the same box with the named reports removed, rewritten through
/// `feedback::prune` in one atomic step.
///
/// At least one filter is required. A prune with no filter would mean "empty
/// the box", which is one typo away from deleting the machine's whole history,
/// and the command refuses rather than guess. Filters combine as a filter on
/// the same report: `--before DATE` selects what is older than DATE,
/// `--worker NAME` what one worker filed, and together they mean "that worker's
/// old reports".
fn cmd_feedback_prune(tail: &[String]) -> Result<i32, String> {
    let mut before: Option<u64> = None;
    let mut worker: Option<String> = None;
    let mut dry_run = false;
    let mut json = false;
    let mut i = 0;
    while i < tail.len() {
        match tail[i].as_str() {
            "--before" => {
                let value = tail
                    .get(i + 1)
                    .ok_or("mx feedback prune --before needs a date")?;
                before = Some(crate::feedback::parse_timestamp(value).ok_or_else(|| {
                    format!(
                        "invalid --before `{}`; expected YYYY-MM-DD or an RFC 3339 stamp (2026-11-22T17:16:26Z)",
                        util::display_safe(value, false)
                    )
                })?);
                i += 2;
            }
            "--worker" => {
                worker = Some(
                    tail.get(i + 1)
                        .ok_or("mx feedback prune --worker needs a name")?
                        .clone(),
                );
                i += 2;
            }
            "--dry-run" => {
                dry_run = true;
                i += 1;
            }
            "--json" => {
                json = true;
                i += 1;
            }
            other => {
                return Err(format!(
                    "unknown feedback prune option `{other}`\n\n  usage: mx feedback prune (--before DATE | --worker NAME) [--dry-run] [--json]"
                ));
            }
        }
    }
    if before.is_none() && worker.is_none() {
        return Err("mx feedback prune needs --before DATE or --worker NAME".to_string());
    }
    // The predicate is the drop set, so two filters narrow each other: a
    // report survives when it fails either one.
    let doomed = |entry: &crate::feedback::Entry| match (before, worker.as_deref()) {
        (Some(limit), Some(name)) => entry.ts < limit && entry.worker == name,
        (Some(limit), None) => entry.ts < limit,
        (None, Some(name)) => entry.worker == name,
        (None, None) => false,
    };
    let file = crate::feedback::path();
    if dry_run {
        let entries = crate::feedback::read(&file);
        let dropped: Vec<&crate::feedback::Entry> =
            entries.iter().filter(|entry| doomed(entry)).collect();
        for entry in &dropped {
            println!(
                "would drop {}  worker={}  {}",
                crate::log::iso8601(entry.ts),
                util::display_safe(&entry.worker, false),
                summarize(&entry.feedback)
            );
        }
        if json {
            println!(
                "{{\"kept\":{},\"dropped\":{},\"path\":{}}}",
                entries.len() - dropped.len(),
                dropped.len(),
                registry::json_string(&file.display().to_string())
            );
        } else {
            println!(
                "would prune {} of {} reports (dry run, nothing written)",
                dropped.len(),
                entries.len()
            );
            println!("{}", file.display());
        }
        return Ok(0);
    }
    let (kept, dropped) = crate::feedback::prune(&file, |entry| !doomed(entry))?;
    let total = kept + dropped;
    if json {
        println!(
            "{{\"kept\":{kept},\"dropped\":{dropped},\"path\":{}}}",
            registry::json_string(&file.display().to_string())
        );
    } else {
        println!("pruned {dropped} of {total} reports");
        println!("{}", file.display());
    }
    Ok(0)
}

/// One line of a report for `--dry-run`: the first line of the feedback, cut to
/// the width of a terminal line.
fn summarize(text: &str) -> String {
    shorten_path(
        &util::display_safe(text.lines().next().unwrap_or("").trim(), false),
        70,
    )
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
            // One pass over the workers to count each objective, instead of a
            // full scan per objective document (and another per orphan check).
            let mut counts: std::collections::HashMap<&str, usize> =
                std::collections::HashMap::new();
            for worker in &workers {
                if !worker.objective.is_empty() {
                    *counts.entry(&worker.objective).or_insert(0) += 1;
                }
            }
            let count = |slug: &str| counts.get(slug).copied().unwrap_or(0);
            if json {
                let stdout = std::io::stdout();
                let mut out = std::io::BufWriter::new(stdout.lock());
                write!(out, "[").map_err(|e| e.to_string())?;
                for (i, (slug, path)) in entries.iter().enumerate() {
                    if i > 0 {
                        write!(out, ",").map_err(|e| e.to_string())?;
                    }
                    write!(
                        out,
                        "{{\"objective\":{},\"workers\":{},\"path\":{}}}",
                        registry::json_string(slug),
                        count(slug),
                        registry::json_string(&path.display().to_string())
                    )
                    .map_err(|e| e.to_string())?;
                }
                writeln!(out, "]").map_err(|e| e.to_string())?;
                out.flush().map_err(|e| e.to_string())?;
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
                    println!(
                        "{:<28} {:<8} {}",
                        util::display_safe(slug, false),
                        count(slug),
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

pub(crate) fn cmd_restart(root: &Path, cfg: &Config, args: &[String]) -> Result<i32, String> {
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
    let name = name.ok_or("mx worker restart needs a worker name")?;
    let options = worker::RestartOptions {
        fresh,
        sandbox,
        mx_tools,
        model,
    };
    let agent = worker::restart_with(root, cfg, &name, options)?;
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
    // The listing behind `named_in` is taken only when a `--flag` argument
    // actually appears, so `kill NAME` still parses the store once.
    let mut listed: Option<Vec<Worker>> = None;
    if let Some(other) = args.iter().find(|a| {
        a.starts_with("--")
            && *a != "--forget"
            && *a != "--force"
            && !named_in(&mut listed, root, a.as_str())
    }) {
        if other == "--purge" {
            return Err(
                "unknown kill option `--purge`: not implemented yet; kill closes the tmux\n  session and keeps the record (--forget removes the record)".to_string(),
            );
        }
        return Err(format!(
            "unknown kill option `{}`\n\n  usage: mx worker kill NAME [--forget] [--force]",
            util::display_safe(other, false)
        ));
    }
    // The flag may precede the name ("kill --forget NAME"); taking the
    // first argument blindly made `--forget` the worker name, so the command
    // printed success while removing nothing.
    let forget = args.iter().any(|a| a == "--forget");
    // A worker that closes its own session dies before it can report, so the
    // kill is refused unless the caller insists. See `worker::check_self_kill`.
    let force = args.iter().any(|a| a == "--force");
    let name = args
        .iter()
        // Skip only the flags themselves: a worker name may legally start with
        // a single dash, and rejecting it was a regression.
        .find(|a| a.as_str() != "--forget" && a.as_str() != "--force")
        .ok_or("mx kill needs a worker name")?;
    worker::kill(root, tmux, name, forget, force)?;
    if forget {
        println!("{} removed", util::display_safe(name, false));
    } else {
        println!("{} closed", util::display_safe(name, false));
    }
    Ok(0)
}

/// `mx worker prune [--done] [--failed] [--forget] [--dry-run]`.
///
/// Bulk-remove finished workers. After a wave the only way to clear a screen
/// full of done sessions was a `kill --forget` loop, one process per worker;
/// prune does the same kill+forget for every selected record in a single pass.
///
/// It reuses [`worker::kill`] with `forget = true`, so the tmux argv, the
/// descendant cascade, the sandbox teardown and the Prime stop are byte for
/// byte what `mx worker kill NAME --forget` already does - the fake-tmux log
/// contract is unchanged. A worker already taken by an earlier cascade (a
/// selected child of a selected parent) is a harmless no-op inside
/// `worker::kill`.
///
/// Scope is the safe default: with no selector, only `done` workers are
/// touched. `--failed` widens the set to the `error` workers (the status the
/// registry stores for a failed run); `--done` makes the default explicit and
/// unions with `--failed` when both are given.
///
/// Forgetting the record is what prune always does - the point is to clear the
/// list, not just close panes. `--forget` is accepted so `prune --done
/// --forget` reads the same as `kill NAME --forget`, but it changes nothing.
/// `--dry-run` lists the set and removes nothing.
pub(crate) fn cmd_prune(root: &Path, tmux: &Tmux, args: &[String]) -> Result<i32, String> {
    let mut done = false;
    let mut failed = false;
    let mut dry_run = false;
    // `--parent NAME` scopes the prune to one subtree, which is what `kill`
    // already takes with the worker. No `--root` flag: an empty parent is
    // already the roots, and a flag for it would be a second spelling.
    let mut parent: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        i += 1;
        match arg {
            "--done" => done = true,
            "--failed" => failed = true,
            // Accepted for symmetry with `kill --forget`; prune forgets by
            // default, so the flag is a documented no-op.
            "--forget" => {}
            "--dry-run" => dry_run = true,
            "--parent" => {
                parent = Some(args.get(i).ok_or("--parent needs a worker name")?.clone());
                i += 1;
            }
            other => {
                return Err(format!(
                    "unknown prune option `{}`\n\n  usage: mx worker prune [--done] [--failed] [--forget] [--dry-run] [--parent NAME]",
                    util::display_safe(other, false)
                ));
            }
        }
    }
    // Default scope is done only; --failed widens it to the error workers.
    let want_done = done || !failed;
    // One snapshot for the whole prune: the same records feed the dry-run
    // listing, the per-worker kill and the descendant walk inside it, so a
    // large prune does not re-parse the registry once per removed worker.
    let all = registry::list(root)?;
    let selected: Vec<Worker> = all
        .iter()
        .filter(|w| parent.as_ref().is_none_or(|p| &*w.parent == p.as_str()))
        .filter(|w| (want_done && &*w.status == "done") || (failed && &*w.status == "error"))
        .cloned()
        .collect();
    if selected.is_empty() {
        println!("no matching workers to prune");
        return Ok(0);
    }
    if dry_run {
        println!("would prune {} worker(s):", selected.len());
        for w in &selected {
            println!("  {}", util::display_safe(&w.name, false));
        }
        return Ok(0);
    }
    let mut removed = 0;
    for w in &selected {
        worker::kill_with_list(&all, root, tmux, &w.name, true, false)?;
        removed += 1;
        println!("{} pruned", util::display_safe(&w.name, false));
    }
    println!("pruned {removed} worker(s)");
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
    let _ = worker::kill(root, tmux, &name, true, false);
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
        "if ( echo done; date +%s ) > {} 2>/dev/null; then echo mxprobe-channel=yes; else echo mxprobe-channel=no; fi; ",
        crate::util::shell_quote(&channel.display().to_string())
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
        models_column: 0,
        models_skip_lines: 0,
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
            memory_mb: None,
            pending: false,
            approve_timeout_secs: 0,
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
    // A writable `.mx` is the failure this check looks for; never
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
            label: ".mx read-only".to_string(),
            ok: output.contains("mxprobe-state=readonly"),
        },
        SandboxCheck {
            label: "status channel writable".to_string(),
            ok: channel_ok,
        },
    ];
    let _ = worker::kill(root, tmux, &name, true, false);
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
pub(crate) fn cmd_sandbox_test(
    root: &Path,
    socket_arg: Option<String>,
    args: &[String],
) -> Result<i32, String> {
    let json = args.iter().any(|a| a == "--json");
    let requested = args
        .iter()
        .find(|a| !a.starts_with("-"))
        .map(|a| a.to_string());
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
        let stdout = std::io::stdout();
        let mut out = std::io::BufWriter::new(stdout.lock());
        write!(out, "[").map_err(|e| e.to_string())?;
        for (i, report) in reports.iter().enumerate() {
            if i > 0 {
                write!(out, ",").map_err(|e| e.to_string())?;
            }
            write!(out, "{}", report.to_json_line()).map_err(|e| e.to_string())?;
        }
        writeln!(out, "]").map_err(|e| e.to_string())?;
        out.flush().map_err(|e| e.to_string())?;
    } else {
        for report in &reports {
            print!("{}", report.human());
        }
    }
    let failed = reports.iter().filter(|report| !report.ok()).count();
    if failed > 0 {
        eprintln!(
            "mx: {} of {} sandbox profile(s) failed",
            failed,
            reports.len()
        );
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
        let stdout = std::io::stdout();
        let mut out = std::io::BufWriter::new(stdout.lock());
        write!(
            out,
            "{{\"path\":{},\"lines\":[",
            registry::json_string(&path.display().to_string())
        )
        .map_err(|e| e.to_string())?;
        for (i, line) in entries.iter().enumerate() {
            if i > 0 {
                write!(out, ",").map_err(|e| e.to_string())?;
            }
            write!(out, "{}", registry::json_string(line)).map_err(|e| e.to_string())?;
        }
        writeln!(out, "]}}").map_err(|e| e.to_string())?;
        out.flush().map_err(|e| e.to_string())?;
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

/// `mx history` — the global audit trail of every mx invocation and error.
///
/// Reads `state_home()/history.log`, the cross-project counterpart to the
/// per-project `mx log`. Works with no project state and a broken config, so it
/// sits next to `log` in the early dispatch.
pub(crate) fn cmd_history(args: &[String]) -> Result<i32, String> {
    let mut lines = 40usize;
    if let Some(pos) = args.iter().position(|a| a == "--lines" || a == "-n") {
        lines = args
            .get(pos + 1)
            .and_then(|v| v.parse().ok())
            .ok_or("--lines needs a number")?;
    }
    let json = args.iter().any(|a| a == "--json");
    let only_path = args.iter().any(|a| a == "--path");
    let path = log::history_path();
    if only_path {
        println!("{}", util::display_safe(&path.display().to_string(), false));
        return Ok(0);
    }
    let entries = log::read_tail(&path, lines).unwrap_or_default();
    if json {
        let stdout = std::io::stdout();
        let mut out = std::io::BufWriter::new(stdout.lock());
        write!(
            out,
            "{{\"path\":{},\"lines\":[",
            registry::json_string(&path.display().to_string())
        )
        .map_err(|e| e.to_string())?;
        for (i, line) in entries.iter().enumerate() {
            if i > 0 {
                write!(out, ",").map_err(|e| e.to_string())?;
            }
            write!(out, "{}", registry::json_string(line)).map_err(|e| e.to_string())?;
        }
        writeln!(out, "]}}").map_err(|e| e.to_string())?;
        out.flush().map_err(|e| e.to_string())?;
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

/// `MemAvailable` from `/proc/meminfo`, in MiB. This is the number a
/// `--memory-budget` has to be set against, and the one thing mx cannot infer
/// from a worker record.
fn available_memory_mib() -> Option<u64> {
    let text = std::fs::read_to_string("/proc/meminfo").ok()?;
    let line = text.lines().find(|l| l.starts_with("MemAvailable:"))?;
    let kb: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kb / 1024)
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
    // The one number `--memory-budget` needs and mx cannot know on its own:
    // the budget is declared per worker, so the operator has to see what the
    // host actually has to set it against.
    match available_memory_mib() {
        Some(mib) => println!("memory      MemAvailable {} MiB", mib),
        None => println!("memory      MemAvailable unknown (/proc/meminfo unreadable)"),
    }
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
    // `which` walks PATH with one `stat` per directory, and doctor asks for
    // every enabled harness and every sandbox in one pass. Memoize the answer
    // per binary: the same diagnostics, one PATH walk per distinct command.
    let mut which_cache: HashMap<String, Option<PathBuf>> = HashMap::new();
    let mut which_cached = |bin: &str| {
        which_cache
            .entry(bin.to_string())
            .or_insert_with(|| which(bin))
            .clone()
    };
    for h in cfg.enabled_harnesses() {
        let bin = first_token(&h.command);
        let bin = bin.trim().trim_matches('"').trim_matches('\'').to_string();
        let required = h.name == cfg.general.default_harness;
        let installed = which_cached(&bin).is_some();
        match which_cached(&bin) {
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
        // MCP wiring: an unwired server is invisible everywhere else, and a
        // missing one is the difference between "mx tools work" and "the agent
        // has no tools". Never fails doctor: lazy wiring is legal, and the
        // harness row above already owns the only failure (missing default).
        // An absent binary prints the same `missing (skipped)` as
        // `mx mcp install` (main.rs:418-424), so the two commands agree.
        if !installed {
            println!(
                "mcp         {:<8} missing (skipped)",
                util::display_safe(&h.name, false)
            );
        } else {
            let kind = crate::harness::HarnessKind::from_name(&h.name);
            match crate::mcpconfig::mcp_wiring_path(root, kind) {
                Some((scope, path)) => {
                    let status = if path.is_file() { "ok" } else { "unwired" };
                    println!(
                        "mcp         {:<8} {:<7} {} {}",
                        util::display_safe(&h.name, false),
                        status,
                        scope,
                        util::display_safe(&path.display().to_string(), false),
                    );
                }
                None => println!(
                    "mcp         {:<8} n/a     (per-worker/launch-arg wiring)",
                    util::display_safe(&h.name, false),
                ),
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
    // `filter_probe` shells out to `ip` and `nft`; the answer is the same for
    // every profile in this run, so probe once and reuse the verdict.
    let mut filter_probe: Option<Result<(), String>> = None;
    for sandbox in &cfg.sandboxes {
        // Profile names and commands come from config and are printed several
        // times below; sanitize once so no path can leak an escape.
        let name = util::display_safe(&sandbox.name, false);
        let command = util::display_safe(&sandbox.command, false);
        match which_cached(&sandbox.command) {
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
                let probe = filter_probe
                    .get_or_insert_with(crate::sandbox::filter_probe);
                match probe {
                    Ok(()) => println!(
                        "sandbox     {:<8} filter available (ip + nft, CAP_NET_ADMIN)",
                        name
                    ),
                    Err(e) => {
                        println!(
                            "sandbox     {:<8} filter unavailable: {}; this profile will fail to start",
                            name,
                            util::display_safe(e, false)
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
    let live_sessions: std::collections::HashSet<String> = tmux.sessions().into_iter().collect();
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
        "unknown worker `{}` ({})",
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
mod cli_tests {
    use super::*;
    use crate::help::{command_help, command_path, help_request, unimplemented_worker_hint, HELP};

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

    /// `mx worker status NAME --json` must not read as a status write: the
    /// flag is not a value, and "invalid status `--json`" said it was.
    #[test]
    fn an_option_in_a_status_slot_is_a_usage_error() {
        let root = Path::new("/tmp");
        for args in [
            strings(&["someone", "--json"]),
            strings(&["--json"]),
            strings(&["someone", "done", "--json"]),
        ] {
            let err = cmd_status(root, &args).unwrap_err();
            assert!(
                err.contains("is an option, not a worker name or a status"),
                "{err}"
            );
            assert!(err.contains(STATUS_USAGE), "{err}");
            assert!(!err.contains("invalid status"), "{err}");
        }
        // A real state word still reaches the status write, which is what
        // rejects it: the flag guard must not swallow the value case.
        let err = cmd_status(root, &strings(&["someone", "bogus"])).unwrap_err();
        assert!(err.contains("invalid status"), "{err}");
    }

    /// `--fail=false` is the boolean spelling of "this went fine".
    #[test]
    fn submit_result_takes_the_boolean_form_of_ok_and_fail() {
        assert_eq!(submit_ok_value("--fail=false", "--fail"), Ok(true));
        assert_eq!(submit_ok_value("--fail=true", "--fail"), Ok(false));
        assert_eq!(submit_ok_value("--ok=false", "--ok"), Ok(false));
        assert_eq!(submit_ok_value("--ok=TRUE", "--ok"), Ok(true));
        let err = submit_ok_value("--fail=maybe", "--fail").unwrap_err();
        assert!(err.contains("takes true or false"), "{err}");
        assert!(err.contains("maybe"), "{err}");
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

    /// The refusal names the worker that was asked for and what the caller may
    /// read, and it caps the list so a parent with a hundred descendants still
    /// gets one readable line.
    #[test]
    fn an_out_of_scope_refusal_names_the_worker_and_caps_the_list() {
        let allowed: HashSet<String> = (0..12).map(|n| format!("w{n:02}")).collect();
        let text = outside_channel_scope("sibling", &allowed);
        assert!(text.contains("`sibling`"), "{text}");
        assert!(text.contains("w07"), "{text}");
        assert!(text.contains("…, 4 more"), "{text}");
        // Sorted, so the eight shown are the first eight names and the rest
        // are counted, not listed.
        assert!(!text.contains("w08"), "{text}");
        // A set with nothing in it still reads as a sentence.
        let text = outside_channel_scope("sibling", &HashSet::new());
        assert_eq!(
            text,
            "worker `sibling` is outside your subtree; you may read: nothing"
        );
    }
}
