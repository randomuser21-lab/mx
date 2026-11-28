//! The machine-wide feedback box.
//!
//! An agent that hits a bug, a missing capability or a confusing message calls
//! `report_feedback`. The report lands in one append-only JSONL file on the
//! machine, not in a project: feedback from every worker of every project is
//! collected in the same place, so it survives a worktree being removed and is
//! readable long after the session that produced it is gone.
//!
//! Each line carries the report, the context the agent chose to include, and
//! the identity mx already knows (worker, parent, project root, session,
//! harness). Text is JSON-escaped, so a multi-line report is still one line and
//! the file stays parseable without a cursor.
//!
//! The location is `$XDG_DATA_HOME/multiplexeur/feedback.jsonl`, or
//! `~/.local/share/multiplexeur/feedback.jsonl`. `MX_FEEDBACK_FILE` overrides it
//! for tests and for anyone who wants the box somewhere else.

use crate::registry::{json_string, Json};
use crate::util::{display_safe, ensure_dir, home_dir, now_secs};
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};

/// Rotate before the file grows past this. A global box must not grow without
/// bound; the previous generation keeps the earlier reports.
const MAX_BYTES: u64 = 4 * 1024 * 1024;
/// A pasted pane is not a report. Keep the diagnosis, drop the tail.
const MAX_TEXT: usize = 4000;

/// One feedback report.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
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
pub fn path() -> PathBuf {
    if let Some(file) = std::env::var_os("MX_FEEDBACK_FILE").filter(|v| !v.is_empty()) {
        return PathBuf::from(file);
    }
    let data = std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| home_dir().map(|home| home.join(".local").join("share")))
        .unwrap_or_else(|| PathBuf::from(".local/share"));
    data.join("multiplexeur").join("feedback.jsonl")
}

/// Fill the identity fields from mx's environment and the worker record.
/// Missing context is not an error: the orchestrator and a harness-started
/// process may carry none of these variables.
pub fn new(root: &Path, feedback: String, context: String) -> Entry {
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
        feedback: clip(&feedback),
        context: clip(&context),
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
    pub fn to_json_line(&self) -> String {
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

    /// Human-readable block. `display_safe(..., true)` keeps the line breaks of
    /// the report but strips the escape sequences an agent may have pasted.
    pub fn display(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!(
            "{}  worker={}  parent={}  project={}  session={}  harness={}\n",
            crate::log::iso8601(self.ts),
            display_safe(&self.worker, false),
            display_safe(&self.parent, false),
            display_safe(&self.root, false),
            display_safe(&self.session, false),
            display_safe(&self.harness, false),
        ));
        out.push_str("  feedback: ");
        out.push_str(&indent(&display_safe(&self.feedback, true)));
        out.push('\n');
        if !self.context.is_empty() {
            out.push_str("  context:  ");
            out.push_str(&indent(&display_safe(&self.context, true)));
            out.push('\n');
        }
        out
    }
}

fn indent(text: &str) -> String {
    let mut out = String::new();
    for (i, line) in text.split('\n').enumerate() {
        if i > 0 {
            out.push_str("\n           ");
        }
        out.push_str(line);
    }
    out
}

/// Append one report. A malformed path is reported so an agent learns that its
/// feedback did not land instead of believing it was heard.
pub fn append(path: &Path, entry: &Entry) -> Result<(), String> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    ensure_dir(dir).map_err(|e| {
        format!(
            "cannot create {}: {}",
            display_safe(&dir.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })?;
    if let Ok(meta) = std::fs::metadata(path) {
        if meta.len() >= MAX_BYTES {
            let rotated = path.with_extension("jsonl.1");
            let _ = std::fs::remove_file(&rotated);
            let _ = std::fs::rename(path, &rotated);
        }
    }
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| {
            format!(
                "cannot open {}: {}",
                display_safe(&path.display().to_string(), false),
                display_safe(&e.to_string(), false)
            )
        })?;
    file.write_all(format!("{}\n", entry.to_json_line()).as_bytes())
        .map_err(|e| {
            format!(
                "cannot write {}: {}",
                display_safe(&path.display().to_string(), false),
                display_safe(&e.to_string(), false)
            )
        })
}

/// Every parseable report in the file, oldest first. A half-written or hand-
/// edited line is skipped rather than hiding the reports around it.
pub fn read(path: &Path) -> Vec<Entry> {
    // Bytes, not `read_to_string`: the box is append-only, up to 4 MiB, and
    // hand-editable, so one invalid byte must not hide every report (and make
    // `prune` answer `(0, 0)` with nothing to clean).
    let Ok(bytes) = std::fs::read(path) else {
        return Vec::new();
    };
    String::from_utf8_lossy(&bytes)
        .lines()
        .filter(|line| !line.trim().is_empty())
        .filter_map(Entry::from_json_line)
        .collect()
}

/// Drop the reports `keep` rejects and rewrite the box in one atomic step.
///
/// `Ok((kept, dropped))` counts reports, not bytes. The rewrite goes through
/// [`crate::util::atomic_write`], so a crash leaves either the old box or the
/// new one — never a truncated file — and the file keeps its mode. Every kept
/// report is written back with [`Entry::to_json_line`], which is exactly what
/// `append` wrote, so a line mx produced survives byte for byte.
///
/// A missing or unreadable file is `(0, 0)`, not an error: pruning a box that
/// was never written is a no-op, and there is no report to name. When nothing
/// would be dropped the file is left alone rather than rewritten with the same
/// bytes.
pub fn prune<F: Fn(&Entry) -> bool>(path: &Path, keep: F) -> Result<(usize, usize), String> {
    let entries = read(path);
    let kept: Vec<&Entry> = entries.iter().filter(|entry| keep(entry)).collect();
    let dropped = entries.len() - kept.len();
    if dropped == 0 {
        return Ok((kept.len(), 0));
    }
    let mut text = String::new();
    for entry in &kept {
        text.push_str(&entry.to_json_line());
        text.push('\n');
    }
    crate::util::atomic_write(path, &text).map_err(|e| {
        format!(
            "cannot rewrite {}: {}",
            display_safe(&path.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })?;
    Ok((kept.len(), dropped))
}

/// The `--before` value of `mx feedback prune`: `YYYY-MM-DD` as midnight UTC,
/// or a full RFC 3339 stamp (`2026-11-22T17:16:26Z`, fraction and offset
/// optional). A date without a time means the start of that day, so
/// `--before 2026-11-22` keeps the 22nd and drops everything older.
///
/// A hand-rolled parser because the box takes a timestamp a human typed and mx
/// has no date dependency; it mirrors `prime::parse_rfc3339_secs`, which is
/// private and insists on a time.
pub fn parse_timestamp(text: &str) -> Option<u64> {
    let text = text.trim();
    let (date, time) = match text.split_once('T') {
        Some((date, time)) => (date, Some(time)),
        None => (text, None),
    };
    let mut parts = date.split('-');
    let year: i64 = parts.next()?.parse().ok()?;
    let month: i64 = parts.next()?.parse().ok()?;
    let day: i64 = parts.next()?.parse().ok()?;
    // A report's `ts` is seconds since the epoch, so nothing older than 1970
    // exists to match. Bounding the year also keeps a 19-digit typo out of the
    // civil-date math below, where it would overflow instead of parsing.
    if parts.next().is_some()
        || !(1970..=9999).contains(&year)
        || !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
    {
        return None;
    }
    let (hour, minute, second, offset) = match time {
        Some(time) => parse_time(time)?,
        None => (0, 0, 0, 0),
    };
    let seconds =
        days_from_civil(year, month, day) * 86_400 + hour * 3_600 + minute * 60 + second - offset;
    u64::try_from(seconds).ok()
}

/// `HH:MM[:SS][.fraction][Z|±HH:MM]`, as `(hour, minute, second, seconds east
/// of UTC)`. A stamp with no offset at all is read as UTC, the way a user
/// typing `2026-11-22T17:16:26` means it.
fn parse_time(text: &str) -> Option<(i64, i64, i64, i64)> {
    let (body, offset) = match text.find(['+', '-']) {
        Some(pos) => {
            let sign = if text.as_bytes()[pos] == b'+' { 1 } else { -1 };
            (&text[..pos], sign * parse_offset(&text[pos + 1..])?)
        }
        None => (text.strip_suffix('Z').unwrap_or(text), 0),
    };
    // The fraction is not seconds: sub-second precision cannot change which
    // whole second a report falls in, and `ts` is whole seconds.
    let mut parts = body.split('.').next()?.split(':');
    let hour: i64 = parts.next()?.parse().ok()?;
    let minute: i64 = parts.next()?.parse().ok()?;
    let second: i64 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    Some((hour, minute, second, offset))
}

/// Seconds east of UTC for an RFC 3339 offset body: `02:00`, `0200` or `02`.
/// The shape is validated instead of collecting digits from anywhere in the
/// string, so `+aa11` and `+02:00junk` are refused rather than guessed.
fn parse_offset(body: &str) -> Option<i64> {
    if body.is_empty() || !body.is_ascii() {
        return None;
    }
    let (hours, minutes) = match body.len() {
        2 => (body, ""),
        4 => (&body[..2], &body[2..]),
        5 if body.as_bytes()[2] == b':' => (&body[..2], &body[3..]),
        _ => return None,
    };
    if !hours.bytes().all(|b| b.is_ascii_digit()) || !minutes.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let hours: i64 = hours.parse().ok()?;
    let minutes: i64 = if minutes.is_empty() {
        0
    } else {
        minutes.parse().ok()?
    };
    if hours > 23 || minutes > 59 {
        return None;
    }
    Some(hours * 3_600 + minutes * 60)
}

// Howard Hinnant's civil-date conversion, with 1970-01-01 as day zero. Same
// helper as `prime` keeps for its own timestamps; duplicated because that one
// is private to the Prime roster.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let yoe = year - era * 400;
    let month = month + if month > 2 { -3 } else { 9 };
    let doy = (153 * month + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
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
