//! The project's diagnostics log.
//!
//! mx is a short-lived CLI: when a command fails, the reason scrolls away with
//! the shell and the next session starts blind. Every problem mx reports - an
//! exit error, a warning, a dashboard action that failed - is appended to
//! `.mx/mx.log`, one line per event, so a later session can read
//! what actually happened instead of guessing.
//!
//! The log belongs to the project. It is written only when `.mx`
//! already exists: a failing command must never create the state directory,
//! because its presence is how `resolve_root` recognises a project root.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

/// Rotate to `mx.log.1` before the file grows past this.
const MAX_BYTES: u64 = 1_048_576;
/// A longer message is a pasted task or a whole pane capture: the first 2000
/// characters carry the diagnosis, the rest only buries the file.
const MAX_MESSAGE: usize = 2000;
/// `cmd=` is the reproduction line; keep it to one screenful.
const MAX_COMMAND: usize = 300;

struct Context {
    path: PathBuf,
    command: String,
}

static CONTEXT: OnceLock<Option<Context>> = OnceLock::new();

/// Point the log at `root`'s `.mx/mx.log`. Called once, right after
/// the project root is resolved. A root without a state directory logs
/// nowhere, on purpose: see the module comment.
pub(crate) fn init(root: &Path) {
    let state = crate::util::project_state_dir(root);
    let context = if state.is_dir() {
        Some(Context {
            path: state.join("mx.log"),
            command: command_line(),
        })
    } else {
        None
    };
    // The root is resolved once per process; a second call is a no-op.
    let _ = CONTEXT.set(context);
}

/// Set while the dashboard owns the terminal: a line on stderr would land in
/// the middle of its picture, and the diff would not repaint over it.
static SCREEN_TAKEN: AtomicBool = AtomicBool::new(false);

/// Say whether the dashboard owns the terminal. Until it gives it back,
/// warnings go to `mx.log` only.
pub(crate) fn set_screen_taken(taken: bool) {
    SCREEN_TAKEN.store(taken, Ordering::SeqCst);
}

/// One warning line for the user, unless the dashboard owns the terminal.
/// Not `eprintln!`: a closed stderr would panic in the middle of the command.
fn print_warning(out: &mut dyn Write, text: &str) {
    if !SCREEN_TAKEN.load(Ordering::SeqCst) {
        let _ = writeln!(out, "warning: {text}");
    }
}

fn context() -> Option<&'static Context> {
    CONTEXT.get().and_then(|c| c.as_ref())
}

/// The log file this root would use, if it has a state directory.
pub(crate) fn candidate(root: &Path) -> Option<PathBuf> {
    let state = crate::util::project_state_dir(root);
    if state.is_dir() {
        Some(state.join("mx.log"))
    } else {
        None
    }
}

/// Append one event. Never fails and never panics: the log is a diagnostic
/// aid, and a broken log must not turn a working command into a failing one.
fn record(level: &str, scope: &str, message: &str) {
    let Some(context) = context() else { return };
    append(
        &context.path,
        &event_line(level, scope, message, &context.command),
    );
}

/// Build one `mx.log` event line. Every event - error or warning - carries
/// the `cmd=` reproduction line (LOG-02: warnings used to omit it, so a
/// warning in the trail could not be tied back to the invocation that
/// produced it). It comes last: the log overlay clips a line at the box, and
/// what it cuts must not be the message. `command` is already redacted by
/// `command_line` callers.
fn event_line(level: &str, scope: &str, message: &str, command: &str) -> String {
    let mut line = String::with_capacity(160 + message.len());
    line.push_str(&iso8601(crate::util::now_secs()));
    line.push_str(" pid=");
    line.push_str(&std::process::id().to_string());
    line.push_str(" v=");
    line.push_str(crate::util::version());
    line.push(' ');
    line.push_str(level);
    line.push(' ');
    // `scope` is display data too: `worker {name}` can carry an arbitrary
    // record name here, so it goes through `display_safe` at write time, not
    // just at read.
    line.push_str(&crate::util::display_safe(scope, false));
    line.push(' ');
    // One event per line: `display_safe` drops escapes and folds newlines, so
    // a multi-line usage error cannot look like several events.
    let mut text = crate::util::display_safe(message, false);
    truncate(&mut text, MAX_MESSAGE);
    line.push_str(&text);
    line.push_str(" cmd=");
    line.push_str(command);
    line.push('\n');
    line
}

pub(crate) fn error(scope: &str, message: &str) {
    record("error", scope, message);
}

fn warn(scope: &str, message: &str) {
    record("warn", scope, message);
}

/// Report a warning the way mx always has (one sanitized stderr line) and log
/// it: the user sees it now, the next session finds it later. Under the
/// dashboard only the log gets it, see [`set_screen_taken`].
pub(crate) fn warning(scope: &str, message: &str) {
    let text = crate::util::display_safe(message, false);
    warn(scope, &text);
    print_warning(&mut std::io::stderr(), &text);
}

fn command_line() -> String {
    // `args_os` + `to_string_lossy`: `std::env::args()` panics on a non-UTF8
    // argv, and this runs on the error path, where a panic
    // would turn a logged failure into a dead mx. The argv is redacted
    // (LOG-02) before it can reach either log file: `cmd=` is a reproduction
    // line, not a place to persist a pasted task or a secret.
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let mut clean = crate::util::display_safe(&redact_argv(&args), false);
    truncate(&mut clean, MAX_COMMAND);
    clean
}

/// Options whose value is free text a user typed (a task brief, a message, a
/// feedback report) or a credential, never an identifier an audit trail
/// needs verbatim. Their values are replaced in logged argv; the option
/// name itself is kept.
const FREE_VALUE_OPTIONS: &[&str] = &[
    "--task",
    "--feedback",
    "--message",
    "--summary",
    "--blocked",
    "--context",
    "--reason",
    "--token",
];

/// Non-free options that take a value: the value is an identifier, path or
/// number the audit trail keeps verbatim, and - crucially for the
/// positional modes below - it must not be mistaken for free positional
/// text (`spawn --name lead <task>`, `broadcast --objective team-x <msg>`).
/// `--opt=value` forms need no entry: they arrive as one token and are kept
/// whole. (`-t` is deliberately absent: a task for `spawn`, a timeout for
/// `wait`.) Free-value options above take precedence over this list.
const VALUE_OPTIONS: &[&str] = &[
    "--name",
    "-n",
    "--harness",
    "-H",
    "--dir",
    "-d",
    "--objective",
    "-O",
    "--model",
    "-m",
    "--approve-timeout",
    "--since",
    "--parent",
    "--timeout",
    "--lines",
    "--file",
    "--max-in-flight",
    "--memory-budget",
    "--stream-timeout",
    "--worker",
    "--limit",
    "--before",
    "--depth",
    "-D",
    "--slots",
    "--ttl",
    "--owner",
    "--wait",
    "--files",
    "--artifact",
    "--self",
];

/// The placeholder a redacted free value becomes: its byte length and a
/// 64-bit FNV-1a hash, enough to correlate two log lines carrying the
/// same text and to tell an empty value from a pasted page, without keeping
/// the text. The hash is unsalted FNV, not a commitment scheme - a short
/// or guessable secret can be dictionary-checked against it; that is the
/// accepted trade for keeping the log useful (see the
/// LOG-02 note on `redact_argv`).
fn redacted_placeholder(value: &str) -> String {
    format!(
        "<redacted len={} hash={:016x}>",
        value.len(),
        crate::util::fnv1a(value)
    )
}

/// How the positional tokens after the command path are treated.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PositionalMode {
    /// Positionals are names/paths/numbers: kept verbatim.
    Plain,
    /// `send`: first positional is the worker name, everything after it -
    /// including tokens starting with `-`, which the send parser treats as
    /// payload - is the message.
    Send,
    /// `broadcast`: every positional is message text; `--objective` and
    /// `--parent` still consume (and keep) a scope name.
    Broadcast,
    /// `spawn`: every positional is task text (the first free argument is
    /// accepted as `--task`); `-t` is also a task option here, where in
    /// `wait` it is a timeout and stays verbatim.
    Spawn,
    /// `deny` / `objective write`: first positional is a name, the rest is
    /// free text (a reason, or the objective document words).
    NameThenFree,
}

/// Render `args` (argv without the program name) for a log line: the
/// command path, option names and identifier values (worker names, paths,
/// numbers) stay, free-text values become `redacted_placeholder`s - both
/// for the known value options in `FREE_VALUE_OPTIONS` (in `--opt value`
/// and `--opt=value` form) and for the positional free text of the
/// commands in `PositionalMode`. A multi-token positional message becomes
/// one placeholder over the joined text, so its length/hash describe the
/// message the caller sent, not single words.
///
/// Audit-vs-leak trade (LOG-02): the log keeps the shape of every
/// invocation (command, options, names, file lists) and reduces free text
/// to length+hash. Callers run the result through `display_safe` (see
/// `command_line`).
pub(crate) fn redact_argv(args: &[String]) -> String {
    // Classify by the command tokens, skipping leading global options
    // (`--root/--socket/-C` and their `=` forms), which are copied verbatim
    // by the main loop like any other option.
    let mut cmd_at = 0;
    while cmd_at < args.len() {
        match args[cmd_at].as_str() {
            "--root" | "--socket" | "-C" => cmd_at = (cmd_at + 2).min(args.len()),
            s if s.starts_with("--root=") || s.starts_with("--socket=") => cmd_at += 1,
            _ => break,
        }
    }
    let verb = args.get(cmd_at).map_or("", String::as_str);
    let sub = args.get(cmd_at + 1).map_or("", String::as_str);
    let mode = match (verb, sub) {
        // The `mx send` / `mx message` spellings are gone; a line written
        // before that (an old script, an old log) still carries the message,
        // so the redaction rule keeps reading them.
        ("send" | "message", _) | ("worker", "send" | "message") => PositionalMode::Send,
        ("worker", "broadcast") | ("broadcast", _) => PositionalMode::Broadcast,
        ("spawn" | "new" | "start", _) | ("worker", "spawn" | "new" | "start") => {
            PositionalMode::Spawn
        }
        ("worker", "deny") | ("deny", _) | ("objective", "write" | "new" | "set") => {
            PositionalMode::NameThenFree
        }
        _ => PositionalMode::Plain,
    };
    // How many leading tokens form the command path and are never treated
    // as positional payload: `worker <sub>` / `feedback <sub>` /
    // `objective <sub>` take two, everything else one (after globals).
    let cmd_tokens =
        if matches!(verb, "worker" | "feedback" | "objective") && cmd_at + 1 < args.len() {
            // `mx worker` with no subcommand is a one-token path.
            cmd_at + 2
        } else {
            (cmd_at + 1).min(args.len())
        };
    let mut out: Vec<String> = Vec::with_capacity(args.len());
    let mut free_words: Vec<String> = Vec::new();
    // Seen a kept name positional (Send/NameThenFree): everything after it
    // is free text, even a token starting with `-`.
    let mut name_seen = false;
    let mut i = 0;
    while i < args.len() {
        let tok = &args[i];
        if i < cmd_tokens {
            out.push(tok.clone());
            i += 1;
            continue;
        }
        // Free positional payload, once started, swallows the rest of the
        // line for Send (after the name) and Broadcast (the message parser
        // agrees: a `-` token after message words is payload). Spawn keeps
        // parsing options after a positional task word, mirroring its
        // parser, so it does not swallow here.
        if (mode == PositionalMode::Send && name_seen)
            || (mode == PositionalMode::Broadcast && !free_words.is_empty())
        {
            free_words.push(tok.clone());
            i += 1;
            continue;
        }
        // Known free-value options, `--opt value` form.
        let free_by_equals = FREE_VALUE_OPTIONS.iter().find(|opt| {
            tok.strip_prefix(**opt)
                .is_some_and(|rest| rest.starts_with('='))
        });
        if let Some(opt) = free_by_equals {
            let value = tok[opt.len() + 1..].to_string();
            out.push(format!("{opt}={}", redacted_placeholder(&value)));
            i += 1;
            continue;
        }
        if FREE_VALUE_OPTIONS.contains(&tok.as_str())
            || (mode == PositionalMode::Spawn && tok == "-t")
        {
            out.push(tok.clone());
            if let Some(value) = args.get(i + 1) {
                out.push(redacted_placeholder(value));
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if mode != PositionalMode::Send && VALUE_OPTIONS.contains(&tok.as_str()) {
            out.push(tok.clone());
            if let Some(value) = args.get(i + 1) {
                out.push(value.clone());
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        match mode {
            PositionalMode::Send => {
                // First token after the command path is the worker name.
                out.push(tok.clone());
                name_seen = true;
                i += 1;
            }
            PositionalMode::Broadcast | PositionalMode::Spawn => {
                if tok.starts_with('-') {
                    out.push(tok.clone());
                    i += 1;
                } else {
                    free_words.push(tok.clone());
                    i += 1;
                }
            }
            PositionalMode::NameThenFree => {
                if tok.starts_with('-') {
                    out.push(tok.clone());
                    i += 1;
                } else if !name_seen {
                    out.push(tok.clone());
                    name_seen = true;
                    i += 1;
                } else {
                    free_words.push(tok.clone());
                    i += 1;
                }
            }
            PositionalMode::Plain => {
                out.push(tok.clone());
                i += 1;
            }
        }
    }
    if !free_words.is_empty() {
        out.push(redacted_placeholder(&free_words.join(" ")));
    }
    out.join(" ")
}

fn append(path: &Path, line: &str) {
    // A failed append is dropped with a stderr warning, never retried
    // unlocked and never panicked on: the log is a diagnostic aid, and the
    // lock failure must be visible to the caller that lost the line without
    // this failure path re-entering the log (which would fail the same way).
    if let Err(e) = append_limited(path, line, MAX_BYTES) {
        let text = format!(
            "cannot append to {}: {}",
            crate::util::display_safe(&path.display().to_string(), false),
            crate::util::display_safe(&e.to_string(), false)
        );
        print_warning(&mut std::io::stderr(), &text);
    }
}

fn append_limited(path: &Path, line: &str, limit: u64) -> std::io::Result<()> {
    // Rotation and the append are one critical section. Without a lock, a
    // concurrent appender that opened `path` before the rename keeps writing to
    // the now-renamed inode: its lines land in `mx.log.1` and vanish from
    // `mx log`. The lock lives on a sidecar file that is never renamed, so
    // every process serialises on the same inode regardless of the rotation.
    // A lock that cannot be taken (sidecar unopenable, `flock` refused or
    // timed out) fails the append outright (LOG-01): the old code swallowed
    // that error and appended unlocked, reopening exactly the rotation race
    // the lock exists to close - silently. The caller (`append`) surfaces
    // the failure as a warning and drops the line instead.
    let lock_file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(lock_path(path))?;
    crate::util::lock_file(&lock_file)?;
    // Rotation keeps the log bounded without a daemon: the previous file is
    // one rename away, and losing the oldest lines is the right trade for a
    // diagnostics trail. No fsync: a log line is not worth stalling the
    // failing path it records.
    if let Ok(meta) = std::fs::metadata(path) {
        if meta.len() >= limit {
            let _ = std::fs::rename(path, rotated_path(path));
        }
    }
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    file.write_all(line.as_bytes())?;
    Ok(())
}

/// The rotated predecessor of `path`: "mx.log" -> "mx.log.1". Appending to
/// the whole name rather than replacing the extension, which would land on
/// "mx.log.1" only by coincidence of the stem.
fn rotated_path(path: &Path) -> PathBuf {
    let mut rotated = path.as_os_str().to_owned();
    rotated.push(".1");
    PathBuf::from(rotated)
}

/// The sidecar lock path for `path`: never renamed, so it is a stable rendezvous
/// for every process appending to the same log.
fn lock_path(path: &Path) -> PathBuf {
    let mut locked = path.as_os_str().to_owned();
    locked.push(".lock");
    PathBuf::from(locked)
}

/// The last `lines` entries across the rotated predecessor and the live
/// file, oldest first (LOG-01).
///
/// Rotation renames the live file to `.1` and the next append creates a
/// fresh one, so right after a rotation the live file holds a single line
/// and every earlier entry sits in `.1`: reading only the live file made
/// `mx log` look empty just when a failure storm had rolled the log. So
/// when the live tail holds fewer than `lines` entries, the missing prefix
/// is read from the tail of `.1` and prepended. A live file that does not
/// exist yet (rotation happened, nothing appended since) reads as empty
/// and the `.1` tail is the answer; when neither file exists the live
/// file's open error is returned, preserving the old not-found contract
/// callers rely on (`dump_log` renders it as an empty log).
pub(crate) fn read_tail(path: &Path, lines: usize) -> std::io::Result<Vec<String>> {
    let rotated = rotated_path(path);
    let current = match read_tail_one(path, lines) {
        Ok(entries) => entries,
        Err(e) => {
            if !rotated.is_file() {
                return Err(e);
            }
            Vec::new()
        }
    };
    if lines == 0 || current.len() >= lines {
        return Ok(current);
    }
    if !rotated.is_file() {
        return Ok(current);
    }
    let missing = lines - current.len();
    let mut older = read_tail_one(&rotated, missing)?;
    older.extend(current);
    Ok(older)
}

/// The last `lines` entries of one file, oldest first.
///
/// Only the tail of the file is read: a bounded window is widened (doubling)
/// until it holds at least `lines` newlines or reaches the start of the file,
/// so `mx log` on the 1 MiB-capped log does not copy the whole
/// file. When the window starts mid-line the leading fragment is dropped,
/// which is exactly the line a whole-file `lines()` would not count, keeping
/// the result byte-identical to reading the file whole.
fn read_tail_one(path: &Path, lines: usize) -> std::io::Result<Vec<String>> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(path)?;
    let len = file.metadata()?.len();
    let mut cap: u64 = 64 * 1024;
    loop {
        let start = len.saturating_sub(cap);
        file.seek(SeekFrom::Start(start))?;
        // Bound the read to the window: without `take` a log that grows while
        // we read would be copied past `start + cap`.
        let mut buf = Vec::new();
        ((&file).take(cap)).read_to_end(&mut buf)?;
        let text = String::from_utf8_lossy(&buf);
        let body = if start == 0 {
            text.as_ref()
        } else {
            match text.find('\n') {
                Some(i) => &text[i + 1..],
                None => "",
            }
        };
        let all: Vec<&str> = body.lines().collect();
        if start == 0 || all.len() >= lines || cap >= len {
            let skip = all.len().saturating_sub(lines);
            return Ok(all[skip..]
                .iter()
                .map(std::string::ToString::to_string)
                .collect());
        }
        cap = (cap * 2).min(len);
    }
}

fn truncate(text: &mut String, max: usize) {
    if text.chars().count() <= max {
        return;
    }
    let cut = text.char_indices().nth(max).map_or(text.len(), |(i, _)| i);
    text.truncate(cut);
    text.push_str("...");
}

/// `2026-11-15T14:57:06Z` from a Unix timestamp. A dependency-free ISO-8601
/// keeps the log sortable and readable; the civil-date walk is Howard
/// Hinnant's `civil_from_days`.
pub(crate) fn iso8601(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let (hour, minute, second) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { year + 1 } else { year };
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> crate::util::TempRoot {
        crate::util::TempRoot::new(&format!("log-{tag}"))
    }

    #[test]
    fn iso8601_matches_known_epochs() {
        assert_eq!(iso8601(0), "1970-01-01T00:00:00Z");
        // A leap day, the classic off-by-one in hand-rolled date math.
        assert_eq!(iso8601(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(iso8601(1_700_000_000), "2023-11-14T22:13:20Z");
    }

    #[test]
    fn append_rotates_at_the_limit() {
        let dir = temp_dir("rotate");
        let path = dir.join("mx.log");
        append_limited(&path, "first\n", 6).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "first\n");
        assert!(!dir.join("mx.log.1").exists());
        // The file is now at the limit, so this append rotates it first.
        append_limited(&path, "second\n", 6).unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.join("mx.log.1")).unwrap(),
            "first\n"
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "second\n");
    }

    #[test]
    fn read_tail_keeps_the_last_lines() {
        let dir = temp_dir("tail");
        let path = dir.join("mx.log");
        append(&path, "one\n");
        append(&path, "two\n");
        append(&path, "three\n");
        assert_eq!(read_tail(&path, 2).unwrap(), vec!["two", "three"]);
        assert_eq!(read_tail(&path, 9).unwrap().len(), 3);
    }

    #[test]
    fn long_messages_are_clipped() {
        let mut text = "a".repeat(MAX_MESSAGE + 5);
        truncate(&mut text, MAX_MESSAGE);
        assert_eq!(text.chars().count(), MAX_MESSAGE + 3);
        assert!(text.ends_with("..."));
    }

    #[test]
    fn candidate_needs_an_existing_state_dir() {
        let dir = temp_dir("candidate");
        assert!(candidate(&dir).is_none());
        let state = crate::util::project_state_dir(&dir);
        std::fs::create_dir_all(&state).unwrap();
        assert_eq!(candidate(&dir).unwrap(), state.join("mx.log"));
    }

    #[test]
    fn read_tail_merges_the_rotated_file() {
        let dir = temp_dir("tail-rotated");
        let path = dir.join("mx.log");
        std::fs::write(dir.join("mx.log.1"), "old1\nold2\nold3\n").unwrap();
        std::fs::write(&path, "new1\nnew2\n").unwrap();
        // The tail spans the rotation boundary, oldest first.
        assert_eq!(
            read_tail(&path, 4).unwrap(),
            vec!["old2", "old3", "new1", "new2"]
        );
        assert_eq!(read_tail(&path, 5).unwrap().len(), 5);
        // A tail that fits in the live file does not need the predecessor.
        assert_eq!(read_tail(&path, 2).unwrap(), vec!["new1", "new2"]);
    }

    #[test]
    fn read_tail_reads_the_rotated_file_when_the_live_one_is_missing() {
        let dir = temp_dir("tail-only-rotated");
        let path = dir.join("mx.log");
        // Rotation renamed the live file and no append has created a new
        // one yet: the log must not read as empty.
        std::fs::write(dir.join("mx.log.1"), "before1\nbefore2\n").unwrap();
        assert_eq!(read_tail(&path, 5).unwrap(), vec!["before1", "before2"]);
        // Neither file: the not-found error is preserved for callers.
        let absent = dir.join("absent.log");
        assert!(read_tail(&absent, 5).is_err());
    }

    #[test]
    fn append_limited_refuses_to_append_without_the_lock() {
        let dir = temp_dir("lock-fails");
        let path = dir.join("mx.log");
        std::fs::write(&path, "first\n").unwrap();
        // A directory where the sidecar lock file must be created: the lock
        // can never be taken. The append must fail instead of proceeding
        // unlocked (which would also rotate past the limit here).
        std::fs::create_dir_all(lock_path(&path)).unwrap();
        let err = append_limited(&path, "second\n", 6)
            .expect_err("an unlockable log must refuse the append");
        assert!(!err.to_string().is_empty());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "first\n");
        assert!(
            !dir.join("mx.log.1").exists(),
            "no rotation happened unlocked"
        );
    }

    #[test]
    fn a_warning_stays_off_the_terminal_the_dashboard_owns() {
        let mut out = Vec::new();
        set_screen_taken(true);
        print_warning(&mut out, "hidden");
        set_screen_taken(false);
        print_warning(&mut out, "shown");
        assert_eq!(out, b"warning: shown\n");
    }

    #[test]
    fn event_line_carries_cmd_for_warnings_too() {
        let warn = event_line("warn", "scope", "careful", "worker list --json");
        assert!(
            warn.ends_with(" warn scope careful cmd=worker list --json\n"),
            "{warn}"
        );
        let error = event_line("error", "cli", "boom", "worker capture ghost");
        assert!(
            error.ends_with(" error cli boom cmd=worker capture ghost\n"),
            "{error}"
        );
    }

    #[test]
    fn redact_argv_keeps_the_command_path_and_identifier_values() {
        // The `cmd=` reproduction line for an ordinary failure keeps the
        // worker name: it is an identifier, not free text.
        assert_eq!(
            redact_argv(&["worker".into(), "capture".into(), "ghost".into()]),
            "worker capture ghost"
        );
        assert_eq!(
            redact_argv(&["worker".into(), "list".into(), "--json".into()]),
            "worker list --json"
        );
        // `-t` is a timeout for `wait`, a task only for `spawn`.
        let wait = redact_argv(&["worker".into(), "wait".into(), "-t".into(), "30".into()]);
        assert!(wait.contains("-t 30"), "{wait}");
    }

    #[test]
    fn redact_argv_redacts_task_values_in_both_forms() {
        let separate = redact_argv(&[
            "worker".into(),
            "spawn".into(),
            "--name".into(),
            "lead".into(),
            "--task".into(),
            "secret task text".into(),
        ]);
        assert!(separate.contains("--name lead"), "{separate}");
        assert!(
            separate.contains("--task <redacted len=16 hash="),
            "{separate}"
        );
        assert!(!separate.contains("secret"), "{separate}");

        let equals = redact_argv(&["worker".into(), "spawn".into(), "--task=secret".into()]);
        assert!(equals.contains("--task=<redacted len=6 hash="), "{equals}");
        assert!(!equals.contains("secret"), "{equals}");

        // A positional spawn task is free text too, options stay readable.
        let positional = redact_argv(&[
            "worker".into(),
            "spawn".into(),
            "--name".into(),
            "lead".into(),
            "do".into(),
            "SECRET".into(),
        ]);
        assert!(positional.contains("--name lead"), "{positional}");
        assert!(positional.contains("<redacted len=9 hash="), "{positional}");
        assert!(!positional.contains("SECRET"), "{positional}");
    }

    #[test]
    fn redact_argv_redacts_send_and_broadcast_messages() {
        let send = redact_argv(&[
            "worker".into(),
            "send".into(),
            "reviewer".into(),
            "hello".into(),
            "secret world".into(),
        ]);
        assert!(send.contains("send reviewer"), "{send}");
        assert!(send.contains("<redacted len=18 hash="), "{send}");
        assert!(!send.contains("secret"), "{send}");
        assert!(!send.contains("hello"), "{send}");

        // A `-` token after the worker name is send payload, not an option.
        let flag_payload = redact_argv(&[
            "worker".into(),
            "send".into(),
            "reviewer".into(),
            "--help".into(),
        ]);
        assert!(!flag_payload.contains("--help"), "{flag_payload}");

        let broadcast = redact_argv(&[
            "worker".into(),
            "broadcast".into(),
            "--objective".into(),
            "team-x".into(),
            "hello".into(),
            "secret".into(),
        ]);
        assert!(broadcast.contains("--objective team-x"), "{broadcast}");
        assert!(broadcast.contains("<redacted len=12 hash="), "{broadcast}");
        assert!(!broadcast.contains("secret"), "{broadcast}");
    }

    #[test]
    fn redact_argv_redacts_feedback_and_result_text() {
        let feedback = redact_argv(&[
            "feedback".into(),
            "report".into(),
            "--feedback=oopssecret".into(),
            "--context".into(),
            "ctxsecret".into(),
        ]);
        assert!(feedback.contains("--feedback=<redacted"), "{feedback}");
        assert!(feedback.contains("--context <redacted"), "{feedback}");
        assert!(!feedback.contains("oopssecret"), "{feedback}");
        assert!(!feedback.contains("ctxsecret"), "{feedback}");

        let result = redact_argv(&[
            "worker".into(),
            "submit-result".into(),
            "--summary".into(),
            "secret summary".into(),
            "--files".into(),
            "a.rs,b.rs".into(),
        ]);
        assert!(result.contains("--files a.rs,b.rs"), "{result}");
        assert!(!result.contains("secret summary"), "{result}");

        let objective = redact_argv(&[
            "objective".into(),
            "write".into(),
            "goal-name".into(),
            "SECRET".into(),
            "words".into(),
        ]);
        assert!(objective.contains("write goal-name"), "{objective}");
        assert!(!objective.contains("SECRET"), "{objective}");
    }
}
