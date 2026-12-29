//! `mx install`, `mx init` and `mx config`: the installation and configuration
//! surfaces. The per-harness work lives with the harness (`mx install` writes
//! the project instructions block there); these commands own the CLI shape and
//! the advice.

use crate::config::{self, Config};
use crate::util::{self, ensure_dir, project_config_path, project_state_dir, which};
use std::fs;
use std::path::{Path, PathBuf};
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
    let file = crate::harness::instructions_file(harness)?;
    let path = crate::config::instructions::write_instructions(root, file)?;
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
            util::display_safe(file, false)
        ),
    }
    Ok(0)
}

pub(crate) fn cmd_init(root: &Path) -> Result<i32, String> {
    // In global mode a leftover `<root>/.mx/config.toml` is not the
    // file this command writes: say so before writing the store copy
    // (deduped against any `Config::load` warning in this process).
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
        // If this file is the broken one, `init` is the repair command: keep it
        // as a backup and write a fresh one. A global file that does not load
        // says nothing about this one, which must then survive.
        if Config::load_failure(root).project.is_none() {
            println!(
                "config already exists: {}",
                util::display_safe(&path.display().to_string(), false)
            );
        } else {
            // A failed backup must not be swallowed: overwriting the broken
            // file after a failed copy would destroy the user's data while
            // printing a backup path that does not exist. Abort before the
            // write so the invalid file is left untouched.
            let backup = back_up(&path).map_err(|e| {
                format!(
                    "cannot back up {}: {}; left the invalid config untouched",
                    util::display_safe(&path.display().to_string(), false),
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
    // The project file is good from here on, so a config that still does not
    // load is broken somewhere `init` never writes. Say it instead of letting
    // the output above read as a repair.
    match Config::load(root) {
        Ok(_) => Ok(0),
        Err(e) => {
            println!();
            print_config_repair_hint(root);
            Err(format!(
                "the global config still does not load, and `mx init` does not repair it: {e}"
            ))
        }
    }
}

/// Copy an invalid config next to itself under the first free
/// `config.toml.invalid[.N]`: an earlier backup may hold the only good copy.
fn back_up(path: &Path) -> std::io::Result<PathBuf> {
    use std::io::Write as _;
    use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
    let content = fs::read(path)?;
    let mode = fs::metadata(path)?.permissions().mode();
    let mut n = 0u32;
    loop {
        let backup = if n == 0 {
            path.with_extension("toml.invalid")
        } else {
            path.with_extension(format!("toml.invalid.{n}"))
        };
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(&backup)
        {
            Ok(mut file) => {
                file.write_all(&content)?;
                return Ok(backup);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => n += 1,
            Err(e) => return Err(e),
        }
    }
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
        "state dir     {}",
        util::display_safe(&util::project_state_dir(root).display().to_string(), false)
    );
}

/// Which file to fix when the config does not load. `mx init` rewrites the
/// project file only, so it is advised for that file only.
pub(crate) fn print_config_repair_hint(root: &Path) {
    let failure = Config::load_failure(root);
    if failure.global.is_some() {
        println!(
            "  fix {} by hand (`mx init` never touches the global file)",
            util::display_safe(&util::global_config_path().display().to_string(), false)
        );
    }
    if failure.project.is_some() {
        println!(
            "  fix {}, or run `mx init` to back it up and write a fresh one",
            util::display_safe(&project_config_path(root).display().to_string(), false)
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
