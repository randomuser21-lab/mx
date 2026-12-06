//! Global-option parsing and the post-command option allowlists.
//!
//! Global options (`--root`/`-C`, `--socket`) are only recognised before the
//! command; past it they may legitimately be part of a task or a message. The
//! allowlists here name the commands whose tail holds no free text, so a
//! `--root`/`--socket` written after them is still a global option.

/// Top-level commands whose tail holds no free text, so a `--root`/`--socket`
/// written after the command is still a global option rather than payload.
/// This is the single definition of the post-command global-option allowlist;
/// `safe_commands_are_real_dispatch_commands` below pins every entry to a real
/// command so it cannot drift from the dispatch in `run`.
pub(super) const SAFE_COMMANDS: &[&str] = &[
    "list",
    "ls",
    "open",
    "attach",
    "go",
    "capture",
    "tail",
    "read",
    "status",
    "restart",
    "kill",
    "rm",
    "delete",
    "doctor",
    "config",
    "plugins",
    "plugin",
    "restore",
    "init",
    "install",
    "mcp",
    // spawn/new take free text via --task, so their tail may legitimately
    // contain --root/--socket/-C; the post-command strip must not touch them.
    "tui",
    "dashboard",
];

/// The `mx worker <sub>` verbs that take no free text, for the same reason as
/// [`SAFE_COMMANDS`]. Pinned to the worker dispatch by the test below.
pub(super) const SAFE_WORKER_SUBCOMMANDS: &[&str] = &[
    // spawn/new/start take free text via --task; keep them out so the strip
    // leaves their tail untouched.
    "list", "ls", "open", "capture", "read", "tail", "children", "inbox", "status", "wait",
    "restart", "kill", "rm", "delete", "prune",
];

pub(super) struct Globals {
    pub(super) root: Option<String>,
    pub(super) socket: Option<String>,
    pub(super) rest: Vec<String>,
}

pub(super) fn extract_globals(args: &[String]) -> Result<Globals, String> {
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
            // `--root=/dir` is the form scripts reach for first; treating
            // it as an unknown command wasted the whole invocation.
            other if other.starts_with("--root=") => {
                let value = other.trim_start_matches("--root=").to_string();
                if value.is_empty() {
                    return Err("--root needs a directory".to_string());
                }
                root = Some(value);
                i += 1;
            }
            other if other.starts_with("--socket=") => {
                let value = other.trim_start_matches("--socket=").to_string();
                if value.is_empty() {
                    return Err("--socket needs a name".to_string());
                }
                socket = Some(value);
                i += 1;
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
    Ok(Globals { root, socket, rest })
}

#[cfg(test)]
mod allowlist_tests {
    use super::{SAFE_COMMANDS, SAFE_WORKER_SUBCOMMANDS};
    use crate::help::command_help;

    // The dispatch in `run` is the source of truth for which commands exist;
    // `help.rs` mirrors it as the authoritative interface. These two guards
    // fail the build if an allowlist entry names a command dispatch does not
    // know, so the post-command `--root`/`--socket` allowlist cannot drift.

    #[test]
    fn safe_commands_are_real_dispatch_commands() {
        for cmd in SAFE_COMMANDS {
            assert!(
                command_help(&[cmd]).is_some(),
                "SAFE_COMMANDS lists `{cmd}`, which no dispatch/help arm knows",
            );
        }
    }

    #[test]
    fn safe_worker_subcommands_are_real_dispatch_commands() {
        // An unknown worker subcommand falls through to the generic worker
        // overview; a real one resolves to its own page.
        let generic = command_help(&["worker", "zzz-not-a-subcommand"])
            .expect("the generic worker help page exists");
        for sub in SAFE_WORKER_SUBCOMMANDS {
            let page = command_help(&["worker", sub])
                .unwrap_or_else(|| panic!("worker subcommand `{sub}` has no help page"));
            assert_ne!(
                page, generic,
                "SAFE_WORKER_SUBCOMMANDS lists `{sub}`, which the worker dispatch does not know",
            );
        }
    }
}