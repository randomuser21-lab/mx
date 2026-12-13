//! `mx install`, `mx init` and `mx config`: the installation and configuration
//! surfaces. The per-harness work lives with the harness (`mx install` writes
//! the project instructions block there); these commands own the CLI shape and
//! the advice.

use crate::config::{self, Config};
use crate::util::{self, ensure_dir, project_config_path, project_state_dir, which};
use std::fs;
use std::path::Path;
/// `mx install [HARNESS]`.
///
/// A worker is controlled through the CLI alone, so there is no harness
/// integration left to write: every built-in but Claude Code reads `AGENTS.md`,
/// and the only thing the command does is put mx's block into that file
/// (CLAUDE.md for Claude Code). The harness argument therefore chooses a file,
/// not an integration — and with no argument the universal one is written.
pub(crate) fn cmd_install(root: &Path, args: &[String]) -> Result<i32, String> {
    if let Some(option) = args.iter().find(|arg| arg.starts_with('-')) {
        return Err(format!(
            "unknown option '{}' for mx install\n\nusage: mx install [HARNESS]",
            util::display_safe(option, false)
        ));
    }
    if let Some(extra) = args.get(1) {
        return Err(format!(
            "unexpected argument '{}' for mx install\n\nusage: mx install [HARNESS]",
            util::display_safe(extra, false)
        ));
    }
    let harness = args.first().map(String::as_str);
    let (file, path) = crate::harness::install(root, harness)?;
    match harness {
        Some(name) => println!(
            "{} integration installed for {}",
            util::display_safe(name, false),
            util::display_safe(&root.display().to_string(), false)
        ),
        None => println!(
            "instructions installed for {}",
            util::display_safe(&root.display().to_string(), false)
        ),
    }
    println!(
        "  {}",
        util::display_safe(&path.display().to_string(), false)
    );
    match harness {
        Some(name) => println!(
            "  restart {} in this project to pick up the instructions",
            util::display_safe(name, false)
        ),
        None => println!(
            "  {} is what every harness but Claude Code reads; `mx install claude` writes CLAUDE.md",
            util::display_safe(&file, false)
        ),
    }
    Ok(0)
}

pub(crate) fn cmd_init(root: &Path) -> Result<i32, String> {
    // In global mode a leftover `<root>/.mx/config.toml` is not the
    // file this command writes: say so before writing the store copy
    // (deduped against any `Config::load` warning in this process).
    config::warn_if_local_config_ignored(root);
    let state_dir = project_state_dir(root);
    ensure_dir(&state_dir).map_err(|e| {
        format!(
            "cannot create {}: {}",
            util::display_safe(&state_dir.display().to_string(), false),
            util::display_safe(&e.to_string(), false)
        )
    })?;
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

/// Every path `mx config` can resolve without parsing a file, plus the state
/// mode. Split out because it is also printed when the config will not parse:
/// the reader still needs to know which file to fix, and the state directory is
/// the one path the old page never printed (`mx log`, `mx objective` and the
/// brief all point into it).
pub(crate) fn print_config_header(root: &Path) {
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
    println!(
        "state mode    {}",
        if util::state_mode_is_local() {
            "local (MX_STATE_MODE=local)"
        } else {
            "global (default)"
        }
    );
    println!(
        "state dir     {}",
        util::display_safe(
            &util::project_state_dir(root).display().to_string(),
            false
        )
    );
    if let Some(ignored) = util::ignored_local_project_config_path(root) {
        println!(
            "ignored       {} (exists but ignored in global mode; set MX_STATE_MODE=local to use it)",
            util::display_safe(&ignored.display().to_string(), false)
        );
    }
}

pub(crate) fn cmd_config(root: &Path, cfg: &Config) -> i32 {
    print_config_header(root);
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
        // Same resolution as `doctor`: the whole command, expanded with the
        // spawn's machine Vars, as one executable.
        } else if crate::worker::harness_binary(h, root).is_some_and(|bin| which(&bin).is_some()) {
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
    0
}
