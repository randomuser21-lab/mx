//! Global-option parsing and the post-command option allowlists.
//!
//! Global options (`--root`/`-C`, `--socket`) are only recognised before the
//! command; past it they may legitimately be part of a task or a message. The
//! allowlists here name the commands whose tail holds no free text, so a
//! `--root`/`--socket` written after them is still a global option.

/// Top-level commands whose tail holds no free text, so a `--root`/`--socket`
/// written after them is still a global option rather than payload.
/// The legacy worker-verb spellings (`mx list`, `mx kill`, ...) are absent on
/// purpose: `dispatch::run` canonicalizes them to `mx worker <sub>` before
/// this allowlist is consulted, and the subcommand side of the same rule is
/// [`SAFE_WORKER_SUBCOMMANDS`]. Pinned to dispatch/help by the tests below.
pub(super) const SAFE_COMMANDS: &[&str] = &[
    "doctor",
    "config",
    "restore",
    "init",
    "install",
    "mcp",
    // CLI-03: tails with no free positional queue, so a post-command
    // --root/--socket is still a global option. `lock acquire -- CMD`
    // keeps its free tail behind `--` (see strip_root_socket); the free
    // queues that must never be stripped are send/spawn/broadcast and
    // their --task/message payloads, which stay off this list.
    "objective",
    "objectives",
    "log",
    "logs",
    "feedback",
    "feedbacks",
    "lock",
    "history",
    "models",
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

/// One global option in either spelling.
pub(super) enum GlobalFlag {
    Root(String),
    Socket(String),
}

/// Recognise one global-option token at `args[i]`: `--root DIR` / `-C DIR`,
/// `--root=DIR`, `--socket NAME`, `--socket=NAME`. Returns the value and how
/// many tokens it consumed.
///
/// This is the single definition of the flag forms. Both parsing passes call
/// it: [`extract_globals`] before the command, [`strip_root_socket`] after a
/// command whose tail holds no free text.
///
/// `Ok(None)` when the token is not a global flag. `Err` when it names one but
/// is missing its value: the pre-command parser refuses the invocation, while
/// the post-command strip keeps the token as payload (the tail belongs to the
/// command's own parser, which reports the mistake in its own words).
pub(super) fn parse_global_flag(
    args: &[String],
    i: usize,
) -> Result<Option<(GlobalFlag, usize)>, String> {
    let token = args[i].as_str();
    if token == "--root" || token == "-C" {
        let value = args
            .get(i + 1)
            .ok_or_else(|| "--root needs a directory".to_string())?;
        return Ok(Some((GlobalFlag::Root(value.clone()), 2)));
    }
    if token == "--socket" {
        let value = args
            .get(i + 1)
            .ok_or_else(|| "--socket needs a name".to_string())?;
        return Ok(Some((GlobalFlag::Socket(value.clone()), 2)));
    }
    // `--root=/dir` is the form scripts reach for first; treating it as an
    // unknown command wasted the whole invocation.
    if let Some(value) = token.strip_prefix("--root=") {
        if value.is_empty() {
            return Err("--root needs a directory".to_string());
        }
        return Ok(Some((GlobalFlag::Root(value.to_string()), 1)));
    }
    if let Some(value) = token.strip_prefix("--socket=") {
        if value.is_empty() {
            return Err("--socket needs a name".to_string());
        }
        return Ok(Some((GlobalFlag::Socket(value.to_string()), 1)));
    }
    Ok(None)
}

/// Strip the global options out of a tail that holds no free text, returning
/// the values found and the arguments kept. The caller decides whether the
/// tail is a `safe` command; this only does the stripping.
pub(super) fn strip_root_socket(rest: &[String]) -> (Option<String>, Option<String>, Vec<String>) {
    let mut root = None;
    let mut socket = None;
    let mut kept = Vec::new();
    let mut i = 0;
    while i < rest.len() {
        // `--` opens a free tail (e.g. `lock acquire NAME -- CMD --root X`
        // runs CMD with its own --root): never strip past it.
        if rest[i] == "--" {
            kept.extend(rest[i..].iter().cloned());
            break;
        }
        match parse_global_flag(rest, i) {
            Ok(Some((GlobalFlag::Root(value), n))) => {
                root = Some(value);
                i += n;
            }
            Ok(Some((GlobalFlag::Socket(value), n))) => {
                socket = Some(value);
                i += n;
            }
            Ok(None) | Err(_) => {
                kept.push(rest[i].clone());
                i += 1;
            }
        }
    }
    (root, socket, kept)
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
        match parse_global_flag(args, i) {
            Ok(Some((GlobalFlag::Root(value), n))) => {
                root = Some(value);
                i += n;
            }
            Ok(Some((GlobalFlag::Socket(value), n))) => {
                socket = Some(value);
                i += n;
            }
            Ok(None) => {
                // `--` ends the global options; anything else is the command
                // and everything after it is the command's own tail.
                before_command = false;
                // `--` itself is consumed; everything after it is payload.
                if args[i] != "--" {
                    rest.push(args[i].clone());
                }
                i += 1;
            }
            Err(e) => return Err(e),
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
