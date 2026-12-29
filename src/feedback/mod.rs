//! The machine-wide feedback box.
//!
//! An agent that hits a bug, a missing capability or a confusing message runs
//! `mx feedback`. The report lands in one append-only JSONL file on the
//! machine, not in a project: feedback from every worker of every project is
//! collected in the same place, so it survives a worktree being removed and is
//! readable long after the session that produced it is gone.
//!
//! Each line carries the report, the context the agent chose to include, and
//! the identity mx already knows (worker, parent, project root, session,
//! harness). Text is JSON-escaped, so a multi-line report is still one line and
//! the file stays parseable without a cursor.
//!
//! The location is `$XDG_DATA_HOME/mx/feedback.jsonl`, or
//! `~/.local/share/mx/feedback.jsonl`. `MX_FEEDBACK_FILE` overrides it
//! for tests and for anyone who wants the box somewhere else.

mod display;
mod list;
mod prune;
mod report;

pub(crate) use list::read;
pub(crate) use prune::prune;
pub(crate) use report::append;

use crate::registry::{json_string, Json};
use crate::util::{display_safe, home_dir, now_secs};
use std::path::{Path, PathBuf};

/// The box's cross-process lock, held across (rotate + append) and across
/// (read + filter + rewrite).
///
/// The box is the one machine-wide store with no project lock: two `mx`
/// processes could append while a prune rewrote the file, and a report
/// acknowledged to an agent was then silently dropped. A rotation had the same
/// hole — a line written into the inode that became `.1` was never read again.
/// The lock lives on a sidecar that is never renamed, so every process
/// serialises on the same inode across a rotation. Failing to take it fails the
/// write, exactly as `log.rs` does: an unlocked fallback would reopen the race
/// the lock exists to close.
fn lock_box(path: &Path) -> Result<std::fs::File, String> {
    let mut name = path.as_os_str().to_os_string();
    name.push(".lock");
    let lock_path = PathBuf::from(name);
    let shown = |p: &Path| display_safe(&p.display().to_string(), false);
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)
        .map_err(|e| {
            format!(
                "cannot open {}: {}",
                shown(&lock_path),
                display_safe(&e.to_string(), false)
            )
        })?;
    crate::util::lock_file(&file).map_err(|e| {
        format!(
            "cannot lock {}: {}",
            shown(&lock_path),
            display_safe(&e.to_string(), false)
        )
    })?;
    Ok(file)
}

/// Run `body` with the box locked. Returns the held lock file as the guard: it
/// releases on drop, including on the error path.
pub(crate) fn with_box_lock<T>(
    path: &Path,
    body: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    let _lock = lock_box(path)?;
    body()
}

/// Rotate before the file grows past this. A global box must not grow without
/// bound; the previous generation keeps the earlier reports.
const MAX_BYTES: u64 = 4 * 1024 * 1024;
/// A pasted pane is not a report. Keep the diagnosis, drop the tail.
const MAX_TEXT: usize = 4000;

/// One feedback report.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Entry {
    pub ts: u64,
    pub worker: String,
    pub parent: String,
    pub root: String,
    pub session: String,
    pub harness: String,
    pub feedback: String,
    pub context: String,
}

/// The file this machine uses. `MX_FEEDBACK_FILE` wins so a test can point the
/// box at a temp path without touching the user's data.
pub(crate) fn path() -> PathBuf {
    if let Some(file) = std::env::var_os("MX_FEEDBACK_FILE").filter(|v| !v.is_empty()) {
        return PathBuf::from(file);
    }
    let data = std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| home_dir().map(|home| home.join(".local").join("share")))
        .unwrap_or_else(|| PathBuf::from(".local/share"));
    data.join("mx").join("feedback.jsonl")
}

/// Fill the identity fields from mx's environment and the worker record.
/// Missing context is not an error: the orchestrator and a harness-started
/// process may carry none of these variables.
pub(crate) fn new(root: &Path, feedback: &str, context: &str) -> Entry {
    let worker = std::env::var("MX_AGENT")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| {
            std::env::var("MX_WORKER")
                .ok()
                .filter(|v| !v.trim().is_empty())
        })
        .unwrap_or_default();
    let parent = std::env::var("MX_PARENT").unwrap_or_default();
    let mut session = std::env::var("MX_AGENT_SESSION").unwrap_or_default();
    let mut harness = String::new();
    if !worker.is_empty() {
        if let Ok(Some(record)) = crate::registry::find(root, &worker) {
            harness = record.harness.to_string();
            if session.is_empty() {
                session = record.session.to_string();
            }
        }
    }
    Entry {
        ts: now_secs(),
        worker,
        parent,
        root: root.display().to_string(),
        session,
        harness,
        feedback: clip(feedback),
        context: clip(context),
    }
}

fn clip(text: &str) -> String {
    let text = text.trim_end_matches('\n');
    if text.chars().count() <= MAX_TEXT {
        return text.to_string();
    }
    let mut out = text.chars().take(MAX_TEXT).collect::<String>();
    out.push_str("\n[truncated by mx]");
    out
}

impl Entry {
    /// One physical line, safe to append to the global file.
    pub(crate) fn to_json_line(&self) -> String {
        format!(
            "{{\"ts\":{},\"worker\":{},\"parent\":{},\"root\":{},\"session\":{},\"harness\":{},\"feedback\":{},\"context\":{}}}",
            self.ts,
            json_string(&self.worker),
            json_string(&self.parent),
            json_string(&self.root),
            json_string(&self.session),
            json_string(&self.harness),
            json_string(&self.feedback),
            json_string(&self.context),
        )
    }

    fn from_json_line(line: &str) -> Option<Entry> {
        let value = Json::parse(line).ok()?;
        let object = value.as_object()?;
        let get = |key: &str| -> String {
            object
                .iter()
                .find(|(name, _)| name == key)
                .and_then(|(_, value)| value.as_str())
                .unwrap_or("")
                .to_string()
        };
        let ts = object
            .iter()
            .find(|(name, _)| name == "ts")
            .and_then(|(_, value)| value.as_u64())
            .unwrap_or(0);
        // `{}` is valid JSON but not a report: an empty feedback field is what
        // distinguishes a half-written or hand-edited line from a real one.
        let feedback = get("feedback");
        if feedback.is_empty() {
            return None;
        }
        Some(Entry {
            ts,
            worker: get("worker"),
            parent: get("parent"),
            root: get("root"),
            session: get("session"),
            harness: get("harness"),
            feedback,
            context: get("context"),
        })
    }
}

/// The `--before` value of `mx feedback prune`: `YYYY-MM-DD` as midnight UTC,
/// or a full RFC 3339 stamp (`2026-11-22T17:16:26Z`, fraction and offset
/// optional). A date without a time means the start of that day, so
/// `--before 2026-11-22` keeps the 22nd and drops everything older.
///
/// The parsing lives in [`crate::util::parse_rfc3339_secs`], shared with the
/// Prime roster so the two can never drift apart again.
pub(crate) fn parse_timestamp(text: &str) -> Option<u64> {
    crate::util::parse_rfc3339_secs(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(feedback: &str, context: &str) -> Entry {
        Entry {
            ts: 1_700_000_000,
            worker: "api".to_string(),
            parent: "lead".to_string(),
            root: "/work".to_string(),
            session: "mx-api".to_string(),
            harness: "codex".to_string(),
            feedback: feedback.to_string(),
            context: context.to_string(),
        }
    }

    #[test]
    fn append_and_read_round_trip_every_field() {
        let dir = crate::util::TempRoot::new("feedback-round");
        let file = dir.path().join("nested/feedback.jsonl");
        append(&file, &entry("button hangs", "clicked save twice")).unwrap();
        append(&file, &entry("no docs", "looking for --json")).unwrap();
        let got = read(&file);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0], entry("button hangs", "clicked save twice"));
        assert_eq!(got[1].context, "looking for --json");
        assert!(std::fs::read_to_string(&file)
            .unwrap()
            .lines()
            .all(|line| !line.is_empty()));
    }

    #[test]
    fn a_multiline_report_stays_one_json_line() {
        let dir = crate::util::TempRoot::new("feedback-lines");
        let file = dir.path().join("feedback.jsonl");
        append(&file, &entry("first\nsecond\nthird", "ctx\nmore")).unwrap();
        let raw = std::fs::read_to_string(&file).unwrap();
        assert_eq!(raw.lines().count(), 1);
        let got = read(&file);
        assert_eq!(got[0].feedback, "first\nsecond\nthird");
        assert_eq!(got[0].context, "ctx\nmore");
    }

    #[test]
    fn malformed_lines_do_not_hide_good_reports() {
        let dir = crate::util::TempRoot::new("feedback-bad");
        let file = dir.path().join("feedback.jsonl");
        std::fs::write(&file, "not json\n{}\n").unwrap();
        append(&file, &entry("still here", "")).unwrap();
        let got = read(&file);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].feedback, "still here");
    }

    #[test]
    fn display_strips_escapes_but_keeps_line_breaks() {
        let text = entry("hello\x1b[2J\nworld", "");
        let shown = text.display();
        assert!(shown.contains("hello"), "{shown}");
        assert!(!shown.contains('\x1b'), "{shown}");
        assert!(shown.contains("world"), "{shown}");
    }

    #[test]
    fn prune_keeps_exactly_the_reports_the_predicate_keeps() {
        let dir = crate::util::TempRoot::new("feedback-prune");
        let file = dir.path().join("feedback.jsonl");
        append(&file, &entry("old", "ctx")).unwrap();
        let fresh = Entry {
            ts: 1_795_305_600,
            ..entry("new", "ctx")
        };
        append(&file, &fresh).unwrap();
        let (kept, dropped) = prune(&file, |e| e.feedback == "new").unwrap();
        assert_eq!((kept, dropped), (1, 1));
        // The kept line is the bytes `append` wrote, not a re-rendering.
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            format!("{}\n", fresh.to_json_line())
        );
    }

    #[test]
    fn prune_ignores_a_missing_box_and_leaves_it_missing() {
        let dir = crate::util::TempRoot::new("feedback-prune-missing");
        let file = dir.path().join("absent.jsonl");
        assert_eq!(prune(&file, |_| true).unwrap(), (0, 0));
        assert!(!file.exists(), "a missing box was created by a prune");
    }

    #[test]
    fn prune_writes_nothing_when_it_drops_nothing() {
        let dir = crate::util::TempRoot::new("feedback-prune-noop");
        let file = dir.path().join("feedback.jsonl");
        append(&file, &entry("keep me", "")).unwrap();
        let before = std::fs::read_to_string(&file).unwrap();
        let (kept, dropped) = prune(&file, |_| true).unwrap();
        assert_eq!((kept, dropped), (1, 0));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), before);
    }

    #[test]
    fn prune_of_everything_leaves_an_empty_parseable_box() {
        let dir = crate::util::TempRoot::new("feedback-prune-all");
        let file = dir.path().join("feedback.jsonl");
        append(&file, &entry("one", "")).unwrap();
        append(&file, &entry("two", "")).unwrap();
        let (kept, dropped) = prune(&file, |_| false).unwrap();
        assert_eq!((kept, dropped), (0, 2));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "");
        assert!(read(&file).is_empty());
    }

    #[test]
    fn a_before_value_takes_a_date_or_an_rfc3339_stamp() {
        // 2026-11-22T00:00:00Z; the day form is midnight, not "now".
        assert_eq!(parse_timestamp("2026-11-22"), Some(1_795_305_600));
        assert_eq!(parse_timestamp("2026-11-22T17:16:26Z"), Some(1_795_367_786));
        assert_eq!(
            parse_timestamp("2026-11-22T17:16:26.810Z"),
            Some(1_795_367_786)
        );
        // 18:16:26+01:00 is the same instant as 17:16:26Z.
        assert_eq!(
            parse_timestamp("2026-11-22T18:16:26+01:00"),
            Some(1_795_367_786)
        );
        // A stamp with no offset is UTC.
        assert_eq!(parse_timestamp("2026-11-22T17:16:26"), Some(1_795_367_786));
        for bad in [
            "",
            "yesterday",
            "2026-13-01",
            "2026-11-32",
            "2026-11-22T17:16:26+xx",
            "2026-11-22T17:16:26+0260",
            "2026-11-22T17:16:26junk",
            "2026-11-22junk",
            // Out of the epoch range a `ts` can hold, and out of the range the
            // civil-date math can take without overflowing.
            "1969-12-31",
            "9000000000000000000-01-01",
            "9999999999999999999-01-01",
        ] {
            assert_eq!(parse_timestamp(bad), None, "{bad:?} parsed");
        }
    }
}
