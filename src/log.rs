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
pub fn init(root: &Path) {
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

fn context() -> Option<&'static Context> {
    CONTEXT.get().and_then(|c| c.as_ref())
}

/// The log file this root would use, if it has a state directory.
pub fn candidate(root: &Path) -> Option<PathBuf> {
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
    // Every error is mirrored to the global history, even when this root has no
    // state directory: the history is the cross-project audit trail, and an
    // error must never be lost just because the project log has nowhere to go.
    if level == "error" {
        let cmd = context()
            .map(|c| c.command.clone())
            .unwrap_or_else(command_line);
        history("error", &format!("cmd={} {}: {}", cmd, scope, message));
    }
    let Some(context) = context() else { return };
    let mut line = String::with_capacity(160 + message.len());
    line.push_str(&iso8601(crate::util::now_secs()));
    line.push_str(" pid=");
    line.push_str(&std::process::id().to_string());
    line.push_str(" v=");
    line.push_str(crate::util::version());
    if level == "error" {
        line.push_str(" cmd=");
        line.push_str(&context.command);
    }
    line.push(' ');
    line.push_str(level);
    line.push(' ');
    // `scope` is display data too: `mcp {name}` puts an arbitrary tool name
    // here, so it goes through `display_safe` at write time, not just at read.
    line.push_str(&crate::util::display_safe(scope, false));
    line.push(' ');
    // One event per line: `display_safe` drops escapes and folds newlines, so
    // a multi-line usage error cannot look like several events.
    let mut text = crate::util::display_safe(message, false);
    truncate(&mut text, MAX_MESSAGE);
    line.push_str(&text);
    line.push('\n');
    append(&context.path, &line);
}

pub fn error(scope: &str, message: &str) {
    record("error", scope, message);
}

fn warn(scope: &str, message: &str) {
    record("warn", scope, message);
}

/// Report a warning the way mx always has (one sanitized stderr line) and log
/// it: the user sees it now, the next session finds it later.
pub fn warning(scope: &str, message: &str) {
    let text = crate::util::display_safe(message, false);
    warn(scope, &text);
    eprintln!("warning: {}", text);
}

/// The global, cross-project history of every mx invocation and every error.
///
/// Unlike `mx.log` (per project, and only written once the project has a state
/// directory), this lives under `state_home()` and is always written: it is the
/// audit trail the user reads to see what mx was asked to do, in every project,
/// and what went wrong. "Always" is per invocation; like `mx.log` the file is
/// rotated to `history.log.1` once it reaches the 1 MiB cap (`MAX_BYTES`), so
/// only the current and previous file are kept.
pub fn history_path() -> PathBuf {
    crate::util::state_home().join("history.log")
}

/// Append one event to the global history. Never fails, never panics.
pub fn history(level: &str, message: &str) {
    let path = history_path();
    if let Some(parent) = path.parent() {
        let _ = crate::util::ensure_dir(parent);
    }
    let mut line = String::with_capacity(160 + message.len());
    line.push_str(&iso8601(crate::util::now_secs()));
    line.push_str(" pid=");
    line.push_str(&std::process::id().to_string());
    line.push(' ');
    line.push_str(level);
    line.push(' ');
    let mut text = crate::util::display_safe(message, false);
    truncate(&mut text, MAX_MESSAGE);
    line.push_str(&text);
    line.push('\n');
    append(&path, &line);
}

fn command_line() -> String {
    // `args_os` + `to_string_lossy`: `std::env::args()` panics on a non-UTF8
    // argv, and this runs on the error path (record -> history), where a panic
    // would turn a logged failure into a dead mx.
    let mut joined = std::env::args_os()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join(" ");
    let mut clean = crate::util::display_safe(&joined, false);
    truncate(&mut clean, MAX_COMMAND);
    joined.clear();
    clean
}

fn append(path: &Path, line: &str) {
    append_limited(path, line, MAX_BYTES);
}

fn append_limited(path: &Path, line: &str, limit: u64) {
    // Rotation and the append are one critical section. Without a lock, a
    // concurrent appender that opened `path` before the rename keeps writing to
    // the now-renamed inode: its lines land in `mx.log.1` and vanish from
    // `mx log`. The lock lives on a sidecar file that is never renamed, so
    // every process serialises on the same inode regardless of the rotation.
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(lock_path(path));
    if let Ok(ref file) = lock {
        let _ = crate::registry::lock_file(file);
    }
    // Rotation keeps the log bounded without a daemon: the previous file is
    // one rename away, and losing the oldest lines is the right trade for a
    // diagnostics trail. No fsync: a log line is not worth stalling the
    // failing path it records.
    if let Ok(meta) = std::fs::metadata(path) {
        if meta.len() >= limit {
            // "mx.log" -> "mx.log.1": append to the whole name rather than
            // replacing the extension, which would land on "mx.log.1" only by
            // coincidence of the stem.
            let mut rotated = path.as_os_str().to_owned();
            rotated.push(".1");
            let _ = std::fs::rename(path, PathBuf::from(rotated));
        }
    }
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = file.write_all(line.as_bytes());
    }
}

/// The sidecar lock path for `path`: never renamed, so it is a stable rendezvous
/// for every process appending to the same log.
fn lock_path(path: &Path) -> PathBuf {
    let mut locked = path.as_os_str().to_owned();
    locked.push(".lock");
    PathBuf::from(locked)
}

/// The last `lines` entries, oldest first.
///
/// Only the tail of the file is read: a bounded window is widened (doubling)
/// until it holds at least `lines` newlines or reaches the start of the file,
/// so a `mx log`/`mx history` on the 1 MiB-capped log does not copy the whole
/// file. When the window starts mid-line the leading fragment is dropped,
/// which is exactly the line a whole-file `lines()` would not count, keeping
/// the result byte-identical to reading the file whole.
pub fn read_tail(path: &Path, lines: usize) -> std::io::Result<Vec<String>> {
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
            return Ok(all[skip..].iter().map(|line| line.to_string()).collect());
        }
        cap = (cap * 2).min(len);
    }
}

fn truncate(text: &mut String, max: usize) {
    if text.chars().count() <= max {
        return;
    }
    let cut = text
        .char_indices()
        .nth(max)
        .map(|(i, _)| i)
        .unwrap_or(text.len());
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
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        year, month, day, hour, minute, second
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> crate::util::TempRoot {
        crate::util::TempRoot::new(&format!("log-{}", tag))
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
        append_limited(&path, "first\n", 6);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "first\n");
        assert!(!dir.join("mx.log.1").exists());
        // The file is now at the limit, so this append rotates it first.
        append_limited(&path, "second\n", 6);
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
        std::fs::create_dir_all(dir.join(".mx")).unwrap();
        assert_eq!(candidate(&dir).unwrap(), dir.join(".mx").join("mx.log"));
    }
}
