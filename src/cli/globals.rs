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
/// [`SAFE_WORKER_SUBCOMMANDS`]. `objective`/`objectives` are entries only as
/// command names: [`SAFE_OBJECTIVE_SUBCOMMANDS`] narrows them to the subcommands
/// without a free-text queue. Pinned to dispatch/help by the tests below.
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
    // queues that must never be stripped are send/spawn/broadcast and their
    // --task/message payloads (off this list), plus objective write/new/set
    // (excluded by SAFE_OBJECTIVE_SUBCOMMANDS).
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
    // No free-text queue either: flags or a single name, with strict parsers
    // in dispatch that name a stray token instead of swallowing it.
    "master",
    "back",
    "home",
    "orchestrator-skill",
    "supervision",
    "orchestrator-prompt",
    "prompt",
];

/// The `objective` subcommands with no free-text queue. `write`/`new`/`set`
/// take the document text as positional arguments, so `--root /x` there is
/// payload and must never be re-read as the project root; the read/remove verbs
/// keep their post-command globals.
pub(super) const SAFE_OBJECTIVE_SUBCOMMANDS: &[&str] =
    &["list", "ls", "show", "cat", "rm", "remove", "delete"];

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

/// The flags that take a value in the safe commands' own parsers, taken as
/// a union over a group's subcommands. This is the strip-side mirror of
/// every `ArgCursor::flag_value` call (plus the hand-written loops in
/// `wait`/`restart`/`prune` and the `mx mcp` `--self`/`--parent` lookup in
/// dispatch, which consume the next token the same way), so the token
/// after one of these flags is payload verbatim and is never re-read as a
/// global option:
///
/// - `feedback report`: `--feedback`/`--message`, `--context`;
///   `feedback list`: `--limit`; `feedback prune`: `--before`, `--worker`.
/// - `lock acquire`: `--slots`, `--wait`, `--ttl`, `--owner`;
///   `lock release`: `--token`.
/// - `log`/`history`: `--lines`/`-n`.
/// - `worker list`: `--objective`/`-O`; `worker capture`: `--lines`/`-n`;
///   `worker children`: `--depth`/`-D`; `worker inbox`: `--since`;
///   `worker wait`: `--timeout`/`-t`, `--objective`/`-O`, `--parent`;
///   `worker restart`: `--mx-tools`, `--model`;
///   `worker prune`: `--parent` (so a worker literally named `--root` can
///   be named as a parent without being eaten as the project root).
/// - `mcp`: `--self`, `--parent`.
///
/// Boolean flags (`--json`, `--stdin`, `--force`, `--forget`, ...) are
/// absent on purpose: they consume nothing, so a `--root` after them is
/// still a global option. `=` forms are absent too: `ArgCursor` matches
/// exact tokens and never splits `--flag=value`, so a `--flag=...` token
/// shields nothing -- but as a *value* (`--feedback --root=/x`) the whole
/// token is kept by the preceding flag. The remaining safe commands
/// (`doctor`, `config`, `restore`, `init`, `install`, `objective`,
/// `models`, `tui`/`dashboard`, and the worker verbs `open`/`status`/
/// `kill`) have no value-taking flag in their parsers, so their tails keep
/// the plain stripping behaviour.
fn value_flags_for(rest: &[String]) -> &'static [&'static str] {
    match rest.first().map(String::as_str) {
        Some("feedback" | "feedbacks") => &[
            "--feedback",
            "--message",
            "--context",
            "--limit",
            "--before",
            "--worker",
        ],
        Some("lock") => &["--slots", "--wait", "--ttl", "--owner", "--token"],
        Some("log" | "logs" | "history") => &["--lines", "-n"],
        Some("mcp") => &["--self", "--parent"],
        Some("worker" | "workers") => match rest.get(1).map(String::as_str) {
            Some("list" | "ls") => &["--objective", "-O"],
            Some("capture" | "read" | "tail") => &["--lines", "-n"],
            Some("children") => &["--depth", "-D"],
            Some("inbox") => &["--since"],
            Some("wait") => &["--timeout", "-t", "--objective", "-O", "--parent"],
            Some("restart") => &["--mx-tools", "--model"],
            Some("prune") => &["--parent"],
            _ => &[],
        },
        _ => &[],
    }
}

/// Strip the global options out of a tail that holds no free text, returning
/// the values found and the arguments kept. The caller decides whether the
/// tail is a `safe` command; this only does the stripping.
///
/// A value-taking flag of the command itself (see [`value_flags_for`])
/// shields the token it consumes: `feedback report --feedback --root
/// --context ctx` keeps `--root` as the feedback text and `ctx` as the
/// context, exactly as `ArgCursor::flag_value` will read them downstream,
/// instead of eating `--context` as the root directory. The same shield
/// covers `--socket`/`-C` and the `--root=`/`--socket=` forms when they
/// sit in that value slot. In every other position a global flag is still
/// consumed as one; a merely positional `--root` (say, a worker name in
/// `capture NAME`) stays ambiguous with it and keeps the current
/// global-wins reading -- only flag values are unambiguous payload.
pub(super) fn strip_root_socket(rest: &[String]) -> (Option<String>, Option<String>, Vec<String>) {
    let value_flags = value_flags_for(rest);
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
        // A flag with a value in this command's parser consumes the next
        // token verbatim, even when it spells a global option: keep the
        // pair unscanned and resume after the value.
        if value_flags.contains(&rest[i].as_str()) {
            kept.push(rest[i].clone());
            i += 1;
            if i < rest.len() {
                kept.push(rest[i].clone());
                i += 1;
            }
            continue;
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

/// Whether a tail holds no free text, so post-command global options may be
/// stripped. The objective group is narrowed to its strict subcommands:
/// `write`/`new`/`set` carry free text where `--root` is payload.
pub(super) fn safe_tail(rest: &[String]) -> bool {
    let Some(command) = rest.first().map(String::as_str) else {
        return false;
    };
    if command == "worker" {
        return rest
            .get(1)
            .is_some_and(|s| SAFE_WORKER_SUBCOMMANDS.contains(&s.as_str()));
    }
    SAFE_COMMANDS.contains(&command)
        && (!matches!(command, "objective" | "objectives")
            || rest
                .get(1)
                .is_some_and(|s| SAFE_OBJECTIVE_SUBCOMMANDS.contains(&s.as_str())))
}

/// Apply the post-command strip only to a safe tail, with a found global
/// option overriding the value read before the command.
pub(super) fn strip_if_safe(
    root: Option<String>,
    socket: Option<String>,
    rest: Vec<String>,
) -> (Option<String>, Option<String>, Vec<String>) {
    if !safe_tail(&rest) {
        return (root, socket, rest);
    }
    let (found_root, found_socket, kept) = strip_root_socket(&rest);
    (found_root.or(root), found_socket.or(socket), kept)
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
    use crate::help::page_for;

    // The dispatch in `run` is the source of truth for which commands exist;
    // `help.rs` mirrors it as the authoritative interface. These two guards
    // fail the build if an allowlist entry names a command dispatch does not
    // know, so the post-command `--root`/`--socket` allowlist cannot drift.

    #[test]
    fn safe_commands_are_real_dispatch_commands() {
        for cmd in SAFE_COMMANDS {
            assert!(
                page_for(&[String::from(*cmd)]).is_ok(),
                "SAFE_COMMANDS lists `{cmd}`, which no dispatch/help arm knows",
            );
        }
    }

    #[test]
    fn safe_worker_subcommands_are_real_dispatch_commands() {
        // A worker subcommand mx knows has its own page; an unknown one is
        // refused by name (CLI-02), so the sentinel below cannot be mistaken
        // for a page that happens to exist.
        let sentinel = ["worker", "zzz-not-a-subcommand"].map(String::from);
        assert!(
            page_for(&sentinel).is_err(),
            "an unknown worker subcommand must not resolve to a page",
        );
        let overview = page_for(&[String::from("worker")])
            .expect("the generic worker help page exists");
        for sub in SAFE_WORKER_SUBCOMMANDS {
            let page = page_for(&[String::from("worker"), String::from(*sub)])
                .unwrap_or_else(|e| panic!("worker subcommand `{sub}` has no help page: {e}"));
            assert_ne!(
                page, overview,
                "SAFE_WORKER_SUBCOMMANDS lists `{sub}`, which the worker dispatch does not know",
            );
        }
    }
}

#[cfg(test)]
mod value_flag_tests {
    use super::{safe_tail, strip_if_safe, strip_root_socket};

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|a| String::from(*a)).collect()
    }

    /// The token consumed by a value-taking flag of the command itself is
    /// payload verbatim (the `ArgCursor::flag_value` rule downstream), so
    /// the post-command strip must hand it back untouched: `--root`,
    /// `--socket`, `-C` and their `=` forms in that slot are values, not
    /// the project root or the tmux socket. Before the shield this ate
    /// the token after the value too (`--root --context` read the root
    /// directory as `--context`).
    #[test]
    fn flag_values_shield_global_looking_tokens() {
        for rest in [
            // The proven feedback case, in both orders.
            &["feedback", "report", "--feedback", "--root", "--context", "ctx"][..],
            &["feedback", "report", "--context", "--root", "--feedback", "text"][..],
            // The other global spellings as a feedback value.
            &["feedback", "report", "--feedback", "--root=/tmp/other", "--context", "ctx"][..],
            &["feedback", "report", "--feedback", "--socket=somewhere", "--context", "ctx"][..],
            &["feedback", "report", "--feedback", "--socket", "--context", "ctx"][..],
            &["feedback", "report", "--feedback", "-C", "--context", "ctx"][..],
            &["feedback", "list", "--limit", "--root"][..],
            // A worker literally named `--root` as a flag value.
            &["feedback", "prune", "--worker", "--root", "--dry-run"][..],
            &["worker", "prune", "--parent", "--root", "--dry-run"][..],
            &["worker", "wait", "--parent", "--root", "--timeout", "5"][..],
            // The remaining proven families, short forms included exactly
            // where the command parser accepts them.
            &["worker", "list", "--objective", "--root", "--json"][..],
            &["worker", "list", "-O", "--socket", "--json"][..],
            &["worker", "list", "--objective", "--root=/x", "--json"][..],
            &["lock", "acquire", "build", "--owner", "--root", "--ttl", "5m"][..],
            &["lock", "acquire", "build", "--owner", "-C", "--ttl", "5m"][..],
            &["lock", "release", "build", "--token", "--socket"][..],
            &["worker", "inbox", "someone", "--since", "--root", "--json"][..],
            &["worker", "children", "someone", "--depth", "--root"][..],
            &["worker", "restart", "someone", "--model", "--root"][..],
            &["worker", "capture", "someone", "--lines", "--socket"][..],
            &["log", "--lines", "--root"][..],
            &["history", "-n", "--socket=foo"][..],
            &["mcp", "--self", "--root", "--parent", "lead"][..],
        ] {
            let (root, socket, kept) = strip_root_socket(&strings(rest));
            assert_eq!(root, None, "{rest:?} must not yield a root");
            assert_eq!(socket, None, "{rest:?} must not yield a socket");
            assert_eq!(kept, strings(rest), "{rest:?} must survive verbatim");
        }
    }

    /// `objective write NAME TEXT...` has a free-text queue: a global-looking
    /// token in the text is payload and must not move the project root.
    #[test]
    fn objective_write_keeps_root_in_text() {
        let rest = strings(&["objective", "write", "name", "--root", "/x"]);
        assert!(!safe_tail(&rest));
        let (root, socket, kept) = strip_if_safe(None, None, rest.clone());
        assert_eq!(root, None);
        assert_eq!(socket, None);
        assert_eq!(kept, rest);
        // The read/remove subcommands keep their old stripping behaviour.
        let (root, _, _) = strip_if_safe(
            None,
            None,
            strings(&["objective", "show", "--root", "/x", "name"]),
        );
        assert_eq!(root.as_deref(), Some("/x"));
        let (root, _, _) = strip_if_safe(
            None,
            None,
            strings(&["objective", "rm", "--root", "/x", "name"]),
        );
        assert_eq!(root.as_deref(), Some("/x"));
    }

    type StripCase<'a> = (&'a [&'a str], Option<&'a str>, Option<&'a str>, &'a [&'a str]);

    /// Outside a value slot a global flag is still a global flag, exactly
    /// as before: after a completed pair, after a boolean flag (which
    /// consumes nothing), and in a command with no value flag at all.
    #[test]
    fn global_flags_still_strip_outside_value_slots() {
        let cases: &[StripCase<'_>] = &[
            (
                &["feedback", "report", "--feedback", "hello", "--root", "/proj", "--context", "ctx"],
                Some("/proj"),
                None,
                &["feedback", "report", "--feedback", "hello", "--context", "ctx"],
            ),
            (
                &["feedback", "report", "--feedback", "hello", "--root=/proj", "--context", "ctx"],
                Some("/proj"),
                None,
                &["feedback", "report", "--feedback", "hello", "--context", "ctx"],
            ),
            (
                &["worker", "list", "--objective", "goal", "--socket", "sock", "--json"],
                None,
                Some("sock"),
                &["worker", "list", "--objective", "goal", "--json"],
            ),
            (
                &["worker", "list", "--json", "--root", "/proj"],
                Some("/proj"),
                None,
                &["worker", "list", "--json"],
            ),
            (
                &["feedback", "report", "--stdin", "--root", "/proj"],
                Some("/proj"),
                None,
                &["feedback", "report", "--stdin"],
            ),
            // Both positions in one tail: the first `--root` is the
            // `--parent` value, the second is the real global option.
            (
                &["worker", "prune", "--parent", "--root", "--dry-run", "--root", "/proj"],
                Some("/proj"),
                None,
                &["worker", "prune", "--parent", "--root", "--dry-run"],
            ),
            (
                &["objective", "show", "--root", "/proj", "goal"],
                Some("/proj"),
                None,
                &["objective", "show", "goal"],
            ),
            (
                &["worker", "capture", "--root", "/proj", "someone"],
                Some("/proj"),
                None,
                &["worker", "capture", "someone"],
            ),
            (
                &["doctor", "--root", "/proj"],
                Some("/proj"),
                None,
                &["doctor"],
            ),
        ];
        for &(rest, want_root, want_socket, want_kept) in cases {
            let (root, socket, kept) = strip_root_socket(&strings(rest));
            assert_eq!(root.as_deref(), want_root, "{rest:?}");
            assert_eq!(socket.as_deref(), want_socket, "{rest:?}");
            assert_eq!(kept, strings(want_kept), "{rest:?}");
        }
    }

    /// A value flag at the end keeps its token (the command parser reports
    /// the missing value in its own words), a `--` eaten as a value does
    /// not open the free tail, and a real `--` still does.
    #[test]
    fn value_flag_edges_keep_the_tail_verbatim() {
        for rest in [
            &["feedback", "report", "--feedback"][..],
            &["lock", "acquire", "build", "--owner", "--", "--ttl", "5"][..],
            &["lock", "acquire", "build", "--", "echo", "--root", "/x"][..],
        ] {
            let (root, socket, kept) = strip_root_socket(&strings(rest));
            assert_eq!(root, None, "{rest:?}");
            assert_eq!(socket, None, "{rest:?}");
            assert_eq!(kept, strings(rest), "{rest:?}");
        }
    }
}
