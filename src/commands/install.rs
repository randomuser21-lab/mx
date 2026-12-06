//! `mx install`, `mx mcp install`, `mx init` and `mx config`: the wiring and
//! configuration surfaces. The setup itself goes through `mcpconfig`, so a
//! plugin hook can take over; these commands own the CLI shape and the advice.

use crate::config::{self, Config};
use crate::mcpconfig;
use crate::util::{self, ensure_dir, first_token, project_config_path, project_state_dir, which};
use std::fs;
use std::path::Path;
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
    let cfg = Config::load(root)?;
    match mcpconfig::install_for(root, &cfg, harness.as_str()) {
        Ok(files) => {
            // A plugin install hook returns no files: say the hook ran, not that
            // files were written.
            if files.is_empty() {
                println!(
                    "{} install hook ran for {}",
                    util::display_safe(harness, false),
                    util::display_safe(&root.display().to_string(), false)
                );
                // The hook owns the install; built-in restart advice does not
                // apply to a wiring mx did not write.
                return Ok(0);
            }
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
                _ => println!(
                    "  restart {} in this project, then check its MCP server list",
                    harness
                ),
            }
            Ok(0)
        }
        Err(e) => Err(e),
    }
}

/// `mx mcp install`: explicit setup of every enabled harness, through the
/// plugins.
///
/// The wiring itself goes through `mcpconfig::setup_for`, so a plugin named
/// after the harness with an `mcp` hook takes over instead of the built-in setup.
pub(crate) fn cmd_mcp_install(root: &Path, cfg: &Config) -> Result<i32, String> {
    let mut failed = 0;
    for h in cfg.enabled_harnesses() {
        let name = util::display_safe(&h.name, false);
        // A missing binary is checked before the setup runs: a setup writes
        // real files (`fx_setup` merges into `~/.fx/mcp.json`), so deciding
        // afterwards would still leave a user-level file behind for a harness
        // that cannot run.
        let result = match harness_binary(h) {
            Some(bin) if util::which(&bin).is_none() => Err(format!(
                "binary `{}` is not on PATH (skipped)",
                util::display_safe(&bin, false)
            )),
            _ => crate::mcpconfig::setup_for(
                root,
                cfg,
                &h.name,
                "",
                "",
                root,
                "",
                &crate::policy::ToolPolicy::all(),
            ),
        };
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
            Err(e) if e.ends_with("(skipped)") => {
                println!("mcp         {:<8} missing (skipped)", name);
            }
            Err(e) => {
                println!(
                    "mcp         {:<8} failed: {}",
                    name,
                    util::display_safe(&e, false)
                );
                failed += 1;
            }
        }
    }
    if failed > 0 {
        return Err(format!("{} harness(es) could not be configured", failed));
    }
    Ok(0)
}

/// The executable a configured harness launches. Every built-in command is a
/// bare name; a configured one may carry a placeholder such as `{home}/bin/fx`,
/// so the command is expanded with empty spawn variables (the way
/// `Harness::build_command` does before a launch) and the first token is taken.
/// `None` when nothing is left, which the caller reads as "not known to be
/// missing" rather than a failure.
fn harness_binary(h: &crate::config::Harness) -> Option<String> {
    let vars = crate::config::Vars {
        name: &h.name,
        task: "",
        dir: "",
        session: "",
        orchestrator: "",
        parent: "",
        root: "",
        brief: "",
        model: "",
        mcp_args: &[],
        prime_session_file: "",
        prime_session_id: "",
        home: "",
        uid: "",
        runtime: "",
        objective: "",
        objective_text: "",
    };
    let bin = util::first_token(&crate::config::expand(h.command.trim(), &vars));
    (!bin.is_empty()).then_some(bin)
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
            // A failed backup must not be swallowed: overwriting the broken
            // file after a failed copy would destroy the user's data while
            // printing a backup path that does not exist. Abort before the
            // write so the invalid file is left untouched.
            fs::copy(&path, &backup).map_err(|e| {
                format!(
                    "cannot back up {} to {}: {}; left the invalid config untouched",
                    util::display_safe(&path.display().to_string(), false),
                    util::display_safe(&backup.display().to_string(), false),
                    util::display_safe(&e.to_string(), false)
                )
            })?;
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
    // The registry `Config::load` already built: reading the manifests again
    // would both cost a second pass and lose the warnings the load reported.
    // Only enabled plugins count, the same set `mx plugins list` shows.
    println!(
        "plugins       {} (mx plugins)",
        cfg.plugins.plugins.iter().filter(|p| p.enabled).count()
    );
    Ok(0)
}
