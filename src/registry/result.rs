//! Which `kind: "result"` line of an outbox speaks for a worker.
//!
//! The outbox outlives a restart and a forget, and two projects that give a
//! worker the same name and directory share one. `submit-result` therefore
//! stamps its line with the project and the incarnation it was written for, and
//! whoever presents "the result of this worker" checks the stamp. Lines written
//! by an older mx, or by hand, have none.

use super::{Json, Worker};
use crate::util::{open_regular, project_state_dir};
use std::borrow::Cow;
use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::Path;

type Fields = [(String, Json)];

/// Longest summary (or `blocked` text) kept on a result line. Past it the line
/// stops being readable by those who need it: a hook gets its report in one
/// environment variable, which Linux caps at 128 KiB.
pub(crate) const MAX_REPORT: usize = 64 << 10;

/// The windows [`last_result`] looks for a line in, smallest first. The largest
/// one holds the longest line `submit-result` writes, with room to spare.
const TAILS: [u64; 3] = [4 << 10, 128 << 10, 2 << 20];

/// Who a result line was written for.
pub(crate) struct Stamp {
    pub project: String,
    pub incarnation: String,
}

impl Stamp {
    pub(crate) fn of(root: &Path, worker: &Worker) -> Stamp {
        Stamp {
            // The directory name of the project state: unique per project path.
            project: project_state_dir(root)
                .file_name()
                .map_or_default(|name| name.to_string_lossy().into_owned()),
            incarnation: incarnation_id(worker),
        }
    }

    /// Whether this line was written for the stamped worker; `None` when the
    /// line does not say.
    pub(crate) fn wrote(&self, line: &Fields) -> Option<bool> {
        let project = text(line, "project")?;
        let incarnation = text(line, "incarnation")?;
        Some(project == self.project && incarnation == self.incarnation)
    }

    /// Whether this raw line is a result of another project or incarnation.
    /// Cheap for every line that carries no stamp.
    pub(crate) fn is_foreign(&self, raw: &[u8]) -> bool {
        const KEY: &[u8] = b"\"incarnation\"";
        raw.windows(KEY.len()).any(|at| at == KEY)
            && std::str::from_utf8(raw)
                .ok()
                .and_then(|raw| Json::parse(raw).ok())
                .is_some_and(|line| self.is_foreign_value(&line))
    }

    /// [`Stamp::is_foreign`] for a line that is parsed already.
    pub(crate) fn is_foreign_value(&self, line: &Json) -> bool {
        line.as_object()
            .is_some_and(|line| is_result(line) && self.wrote(line) == Some(false))
    }
}

/// One incarnation as events, hooks and result lines spell it.
pub(crate) fn incarnation_id(worker: &Worker) -> String {
    let mut out = String::new();
    incarnation_id_into(worker, &mut out);
    out
}

/// [`incarnation_id`] into a buffer the caller uses again.
pub(super) fn incarnation_id_into(worker: &Worker, out: &mut String) {
    use std::fmt::Write as _;
    out.clear();
    let _ = write!(
        out,
        "{}|{}|{}",
        worker.session, worker.created, worker.incarnation
    );
}

pub(super) fn field<'a>(line: &'a Fields, key: &str) -> Option<&'a Json> {
    line.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

fn text<'a>(line: &'a Fields, key: &str) -> Option<&'a str> {
    field(line, key).and_then(Json::as_str)
}

fn is_result(line: &Fields) -> bool {
    text(line, "kind") == Some("result")
}

/// Whether the line is not known to be older than `since` (unix seconds).
pub(crate) fn written_since(line: &Fields, since: u64) -> bool {
    field(line, "at")
        .and_then(Json::as_u64)
        .is_none_or(|at| at >= since)
}

/// The fields of the last result line of `path` that `accept` takes.
///
/// A worker controls its own outbox, so only a regular file is opened, and only
/// its tail is read: a line further back is not the current result any more.
pub(crate) fn last_result(
    path: &Path,
    accept: impl Fn(&Fields) -> bool,
) -> Option<Vec<(String, Json)>> {
    let (mut file, meta) = open_regular(path).ok()?;
    let len = meta.len();
    for window in TAILS {
        let start = len.saturating_sub(window);
        file.seek(SeekFrom::Start(start)).ok()?;
        let mut tail = Vec::new();
        (&mut file).take(len - start).read_to_end(&mut tail).ok()?;
        // A tail that begins mid-line starts with a fragment of it.
        let whole = match tail.iter().position(|b| *b == b'\n') {
            Some(newline) if start > 0 => &tail[newline + 1..],
            None if start > 0 => &[],
            _ => &tail[..],
        };
        let found = String::from_utf8_lossy(whole)
            .lines()
            .rev()
            .filter(|line| line.contains("\"result\""))
            .find_map(|line| match Json::parse(line) {
                Ok(Json::Object(line)) if is_result(&line) && accept(&line) => Some(line),
                _ => None,
            });
        if found.is_some() || start == 0 {
            return found;
        }
    }
    None
}

/// `text`, cut to [`MAX_REPORT`] bytes with a note that says so.
pub(crate) fn bounded_report(text: &str) -> Cow<'_, str> {
    if text.len() <= MAX_REPORT {
        return Cow::Borrowed(text);
    }
    let kept = &text[..text.floor_char_boundary(MAX_REPORT)];
    Cow::Owned(format!(
        "{kept} [truncated by mx: {} of {} bytes kept; write a long report to a file and pass it with --artifact]",
        kept.len(),
        text.len()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_report_is_cut_on_a_character_with_a_note() {
        assert!(matches!(bounded_report("short"), Cow::Borrowed("short")));
        let long = "é".repeat(MAX_REPORT);
        let cut = bounded_report(&long);
        assert!(cut.len() < MAX_REPORT + 200, "{}", cut.len());
        assert!(cut.contains("--artifact"));
    }

    #[test]
    fn the_last_result_is_found_behind_long_and_refused_lines() {
        let root = crate::util::TempRoot::new("last-result");
        let path = root.join("OUTBOX.jsonl");
        let wide = "x".repeat(10_000);
        std::fs::write(
            &path,
            format!(
                "{{\"kind\":\"result\",\"summary\":\"mine\"}}\n\
                 {{\"kind\":\"result\",\"summary\":\"other\",\"pad\":\"{wide}\"}}\n\
                 {{\"kind\":\"note\"}}\n"
            ),
        )
        .unwrap();
        let summary = |accept: &dyn Fn(&Fields) -> bool| {
            last_result(&path, accept).and_then(|line| text(&line, "summary").map(str::to_string))
        };
        assert_eq!(summary(&|_| true).as_deref(), Some("other"));
        assert_eq!(
            summary(&|line| text(line, "summary") != Some("other")).as_deref(),
            Some("mine")
        );
        assert_eq!(summary(&|_| false), None);
    }
}
