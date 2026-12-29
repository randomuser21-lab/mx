//! The data shapes a read produces and a writer appends: one outbox line, the
//! read options and outcome, and the structured result line.
//!
//! Rendering (`render_json`, `result_line`, `json_string_into`) streams into a
//! caller buffer so a full read or a result line costs no per-field `String`.

use crate::registry::{json_string_into, result::Stamp, Json};
use std::path::PathBuf;

use super::cursor::Cursor;

/// Longest --artifact pointer kept; a longer one is a prose body, not a pointer.
pub(crate) const MAX_ARTIFACT: usize = 512;

/// One complete outbox line.
///
/// The line keeps the bytes it was written with plus its parsed form. Both are
/// built once, from the read buffer: `text` is the human path's copy (and the
/// malformed-line fallback), while `render_json` builds the JSON path from the
/// parsed value, so a line is serialized once whichever path is taken.
#[derive(Clone, Debug)]
pub(crate) struct InboxLine {
    /// 1-based line number in OUTBOX.jsonl.
    pub number: u64,
    /// The line exactly as written, without the trailing newline or a trailing
    /// \r.
    pub text: String,
    /// Parsed value; `None` when the line is not valid JSON.
    pub parsed: Option<Json>,
}

impl InboxLine {
    /// Compact JSON value, or `None` for a malformed line.
    pub(crate) fn json_text(&self) -> Option<String> {
        self.parsed.as_ref().map(Json::to_json)
    }

    /// `{"line":N,"json":VALUE}`, or `{"line":N,"json":null,"text":RAW}` on
    /// a malformed line, so the bytes the worker wrote are still readable. The
    /// production paths render into the caller's buffer (see `render_json`);
    /// this owned form is what the unit tests pin the bytes with, so it only
    /// exists in the test build.
    #[cfg(test)]
    pub(crate) fn to_json(&self) -> String {
        let mut out = String::new();
        self.render_json(&mut out);
        out
    }

    /// Render `{"line":N,"json":VALUE}` straight into `out`.
    ///
    /// The line number is formatted with `write!` (no per-line `String`
    /// allocation), and the wrapper is appended in place, so a caller that
    /// builds the whole array (see [`Outcome::lines_json`]) renders each line
    /// into its own buffer instead of allocating a throwaway `to_json`
    /// `String` per line only to copy it. The bytes are identical to
    /// `to_json`.
    ///
    /// A well-formed line is emitted as the parsed value rendered compactly, not
    /// as the bytes it was written with: a foreign line (extra spacing, a
    /// different key order, an escaped character) comes back normalized, and a
    /// malformed line stays `null`. `text` is deliberately not consulted here.
    fn render_json(&self, out: &mut String) {
        use std::fmt::Write as _;
        // `write!` into a `String` is infallible.
        let _ = write!(out, "{{\"line\":{},\"json\":", self.number);
        if let Some(value) = &self.parsed {
            // The compact form is streamed straight into `out`: for a line that
            // was already compact this reproduces `text` byte for byte, and for a
            // foreign one it normalizes, so no `to_json` `String` is allocated
            // just to compare against `text`.
            value.write_into(out);
        } else {
            // `json:null` alone is indistinguishable from a literal `null`
            // payload and threw the text away, while the human output and
            // docs/agent-tools.md both promise `invalid JSON: <text>`. The
            // raw line travels with it instead of being dropped.
            out.push_str("null,\"text\":");
            crate::registry::json_string_into(out, &self.text);
        }
        out.push('}');
    }
}

/// What a read starts from and whether it moves the persisted cursor.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Options {
    /// Explicit starting point from `--since`; bypasses the stored cursor.
    pub since: Option<Cursor>,
    /// Start from zero (`--reset`).
    pub reset: bool,
    /// Write the resulting cursor back. False for a non-destructive `--since`.
    pub persist: bool,
}

pub(crate) struct Outcome {
    /// Path of the OUTBOX.jsonl this read looked at.
    pub path: PathBuf,
    /// False when the worker has no OUTBOX.jsonl at all.
    pub present: bool,
    /// Encoded cursor after the read; absent when there is no file.
    pub cursor: Option<String>,
    pub lines: Vec<InboxLine>,
    /// Complete lines that were not valid JSON.
    pub skipped: usize,
    /// Non-fatal problems: a truncated file, an unreadable cursor file.
    pub warnings: Vec<String>,
}

impl Outcome {
    pub(crate) fn lines_json(&self) -> String {
        // Build the array in one string, rendering each line into it directly
        // (see `InboxLine::render_json`): no intermediate `Vec<String>` and no
        // per-line `to_json` allocation. The bytes match the previous
        // join-of-`to_json` exactly.
        let mut out = String::from("[");
        for (i, line) in self.lines.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            line.render_json(&mut out);
        }
        out.push(']');
        out
    }
}

/// One structured result, as `mx worker submit-result` writes it.
pub(crate) struct ResultLine<'a> {
    pub ok: bool,
    /// `done` when the task succeeded, `error` when it failed.
    pub status: &'a str,
    pub summary: &'a str,
    pub files: &'a [String],
    pub blocked: &'a str,
    /// Paths the worker wrote, in the order given to --artifact.
    pub artifact: &'a [String],
    /// Whose result this is; the tests write unstamped lines, as an older mx
    /// did.
    pub stamp: Option<&'a Stamp>,
}

/// The `{"kind":"result",...}` line a worker appends when it finishes.
///
/// Every field is always written, even empty: a parent parses this, and a key
/// that disappears when it is empty would turn a read into a presence check.
pub(crate) fn result_line(result: &ResultLine<'_>) -> String {
    use std::fmt::Write as _;
    // One buffer for the whole line: the files array used to be a `Vec<String>`
    // of per-file `json_string` results, joined into a second `String` and then
    // copied a third time by `format!`.
    let mut out = String::with_capacity(256);
    // `write!` into a `String` is infallible.
    let _ = write!(
        out,
        "{{\"kind\":\"result\",\"ok\":{},\"status\":",
        result.ok
    );
    json_string_into(&mut out, result.status);
    out.push_str(",\"summary\":");
    json_string_into(&mut out, result.summary);
    out.push_str(",\"files\":[");
    for (i, file) in result.files.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        json_string_into(&mut out, file);
    }
    out.push_str("],\"blocked\":");
    json_string_into(&mut out, result.blocked);
    let _ = write!(out, ",\"at\":{}", crate::util::now_secs());
    if let Some(stamp) = result.stamp {
        out.push_str(",\"project\":");
        json_string_into(&mut out, &stamp.project);
        out.push_str(",\"incarnation\":");
        json_string_into(&mut out, &stamp.incarnation);
    }
    out.push_str(",\"artifact\":[");
    for (i, path) in result.artifact.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        json_string_into(&mut out, path);
    }
    out.push(']');
    out.push('}');
    out
}
