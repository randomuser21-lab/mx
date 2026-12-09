//! The persisted read cursor: its type, its file format, and the orphan sweep.
//!
//! A cursor records how far a channel has been consumed (byte offset and line
//! number). It is stored two ways: the pretty file `save_cursor` writes under
//! the project state dir, and the opaque base64 value `--since` / `--json`
//! exchange. `gc_cursors` reaps cursor files whose worker record is gone.

use crate::registry::{self, Json, Worker};
use crate::util::{atomic_write, display_safe};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use super::base64::{base64_decode, base64_encode};

/// Byte position and line number after the last complete line returned.
///
/// The persisted file stores the fields under their long names
/// (`byte_offset`, `last_line`); `encode`/`decode` turn a cursor into the
/// opaque base64 value that `--json` prints and `--since` accepts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Cursor {
    /// Bytes consumed in OUTBOX.jsonl.
    pub byte_offset: u64,
    /// 1-based number of the last complete line consumed.
    pub last_line: u64,
}

/// The `{"offset":N,"line":M}` shape `Cursor::encode` writes, read without a
/// JSON tree: both numbers are mandatory, and anything else (whitespace, a
/// missing key, an extra field) is not this shape and is left to `Json::parse`.
fn parse_cursor_json(text: &str) -> Option<Cursor> {
    let rest = text.strip_prefix('{')?.strip_suffix('}')?;
    let (offset, rest) = rest.split_once(",\"line\":")?;
    let offset = offset.strip_prefix("\"offset\":")?.parse().ok()?;
    let line = rest.parse().ok()?;
    Some(Cursor {
        byte_offset: offset,
        last_line: line,
    })
}

impl Cursor {
    /// The opaque `--since` / `--json` form.
    ///
    /// The JSON is built in a single fresh buffer and base64-encoded from it, so
    /// the cursor no longer costs a `format!` `String` plus the base64 `String`
    /// on top. The bytes are the ones `decode` and the integration tests pin
    /// (`eyJvZmZzZXQiOjQyMzEsImxpbmUiOjE3fQ==`).
    pub(crate) fn encode(&self) -> String {
        use std::fmt::Write as _;
        let mut json = String::with_capacity(40);
        // `write!` into a `String` is infallible.
        let _ = write!(
            json,
            "{{\"offset\":{},\"line\":{}}}",
            self.byte_offset, self.last_line
        );
        base64_encode(json.as_bytes())
    }

    pub(crate) fn decode(text: &str) -> Result<Cursor, String> {
        // Every failure names the cursor: `--since` gets its value from a
        // caller, and "invalid cursor" is what tells them which argument to
        // fix instead of a bare JSON or UTF-8 complaint.
        let failed = |detail: String| format!("invalid cursor: {detail}");
        let decoded = base64_decode(text.trim()).map_err(failed)?;
        // Fast path: `encode` writes exactly `{"offset":N,"line":M}`, so the two
        // numbers are split out without a UTF-8 `String` and a JSON tree. A
        // cursor from an older mx, or a hand-written one, falls through to the
        // parser below.
        if let Ok(text) = std::str::from_utf8(&decoded) {
            if let Some(cursor) = parse_cursor_json(text) {
                return Ok(cursor);
            }
        }
        let text = String::from_utf8(decoded).map_err(|_| failed("not UTF-8".to_string()))?;
        let value = Json::parse(&text)
            .map_err(|e| failed(format!("not JSON: {}", display_safe(&e, false))))?;
        let obj = value
            .as_object()
            .ok_or_else(|| failed("not an object".to_string()))?;
        let field = |key: &str| {
            obj.iter()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v)
                .and_then(Json::as_u64)
        };
        Ok(Cursor {
            byte_offset: field("offset").ok_or_else(|| failed("missing `offset`".to_string()))?,
            last_line: field("line").ok_or_else(|| failed("missing `line`".to_string()))?,
        })
    }
}

impl Cursor {
    /// Bound this incarnation at forget time (LC-07): seed the persisted
    /// cursor at the outbox's EOF, so a successor spawned under the same
    /// name and directory starts from an empty inbox instead of replaying
    /// this incarnation's result lines. The outbox file itself is kept --
    /// `sandbox/` is user-visible workspace mx does not truncate or delete
    /// (policy in `path.rs`). With no outbox there is nothing to seed past,
    /// so the cursor is dropped as before. A failure here aborts the forget
    /// before the record is removed. Exposed as a `Cursor` associated
    /// function because the cursor and the outbox are the two halves of one
    /// channel incarnation, and the inbox module surface
    /// (`crate::inbox::Cursor`) is already re-exported.
    pub(crate) fn forget_incarnation(root: &Path, worker: &Worker) -> Result<(), String> {
        match super::path::outbox_eof(worker)? {
            Some((byte_offset, last_line)) => save_cursor_after_generation_reset(
                root,
                &cursor_path(root, &worker.name),
                Cursor {
                    byte_offset,
                    last_line,
                },
            ),
            None => remove_cursor(root, &worker.name),
        }
    }
}

/// `<stem>.inbox.cursor` under the project state dir.
pub(crate) fn cursor_path(root: &Path, name: &str) -> PathBuf {
    registry::workers_dir(root).join(format!("{}.inbox.cursor", registry::file_stem(name)))
}

/// Drop the persisted cursor. Called by `mx worker kill --forget` so no orphan
/// file outlives the record.
pub(crate) fn remove_cursor(root: &Path, name: &str) -> Result<(), String> {
    let path = cursor_path(root, name);
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!(
            "cannot remove {}: {}",
            display_safe(&path.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )),
    }
}

/// Run the orphaned-cursor sweep at most once per process; `read` is the inbox
/// entry point and the dashboard reads many workers per refresh.
static CURSORS_GC: AtomicBool = AtomicBool::new(false);

/// A cursor is reapable only once it is old: a fresh cursor may belong to a
/// worker whose record is not listed yet (or a test fixture) and must not be
/// mistaken for an orphan.
fn cursor_is_stale(path: &Path) -> bool {
    const MAX_AGE: std::time::Duration = std::time::Duration::from_secs(3600);
    fs::metadata(path)
        .and_then(|m| m.modified())
        .is_ok_and(|t| t.elapsed().is_ok_and(|age| age > MAX_AGE))
}
/// Drop `.inbox.cursor` / `.messages.cursor` files whose stem has no matching
/// record. A crash between `kill --forget` and the cursor removal (or a record
/// removed by an older version) otherwise leaves a cursor no reader will ever
/// consult. The live stems come from one listing; anything not in that set is
/// an orphan.
pub(crate) fn gc_cursors(root: &Path) {
    if CURSORS_GC.swap(true, Ordering::Relaxed) {
        return;
    }
    let Ok(live) = registry::list(root).map(|workers| {
        workers
            .iter()
            .map(|w| registry::file_stem(&w.name))
            .collect::<std::collections::HashSet<String>>()
    }) else {
        // A registry that will not list must not have its cursors reaped: clear
        // the once-flag so the next pass tries again instead of never sweeping.
        CURSORS_GC.store(false, Ordering::Relaxed);
        return;
    };
    let dir = registry::workers_dir(root);
    let Ok(entries) = fs::read_dir(&dir) else {
        // Same reasoning: a transient read_dir failure must not disable the
        // sweep for the rest of the process.
        CURSORS_GC.store(false, Ordering::Relaxed);
        return;
    };
    let paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    for path in &paths {
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let stem = [".inbox.cursor", ".messages.cursor"]
            .iter()
            .find_map(|suffix| name.strip_suffix(suffix));
        if let Some(stem) = stem {
            if !live.contains(stem) && cursor_is_stale(path) {
                let _ = fs::remove_file(path);
            }
        }
    }
}

/// Most bytes a persisted cursor file may occupy. `save_cursor` writes a
/// few dozen bytes; anything larger is a corrupt or hostile replacement
/// and must fall back to the default cursor instead of being read whole
/// on every inbox pass.
pub(super) const MAX_CURSOR_FILE_BYTES: u64 = 64 * 1024;

pub(super) fn load_cursor(cursor_file: &Path, label: &str) -> (Cursor, Option<String>) {
    let unreadable = |detail: String| {
        format!(
            "{}: unreadable {} cursor ({}), reading from the start",
            display_safe(&cursor_file.display().to_string(), false),
            label,
            detail
        )
    };
    let cannot_read = |e: &std::io::Error| {
        format!(
            "cannot read {}: {}",
            display_safe(&cursor_file.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    };
    // Refuse a symlink or any other non-regular entry, and refuse a file
    // past the cap before reading a byte of it: an unbounded
    // `read_to_string` here turned a planted huge cursor into an OOM on
    // every inbox read. A missing cursor is the normal first-read shape
    // and stays silent.
    let meta = match fs::symlink_metadata(cursor_file) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return (Cursor::default(), None)
        }
        Err(e) => return (Cursor::default(), Some(cannot_read(&e))),
    };
    if !meta.file_type().is_file() {
        return (
            Cursor::default(),
            Some(unreadable("not a regular file".to_string())),
        );
    }
    if meta.len() > MAX_CURSOR_FILE_BYTES {
        return (
            Cursor::default(),
            Some(unreadable(format!(
                "too large: {} bytes, cap {}",
                meta.len(),
                MAX_CURSOR_FILE_BYTES
            ))),
        );
    }
    let mut file = match fs::File::open(cursor_file) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return (Cursor::default(), None)
        }
        Err(e) => return (Cursor::default(), Some(cannot_read(&e))),
    };
    // Re-check the opened inode, so a swap between the stat above and the
    // open (to a device or a huge file) cannot stream past the cap.
    match file.metadata() {
        Ok(opened) if !opened.file_type().is_file() => {
            return (
                Cursor::default(),
                Some(unreadable("not a regular file".to_string())),
            )
        }
        Ok(opened) if opened.len() > MAX_CURSOR_FILE_BYTES => {
            return (
                Cursor::default(),
                Some(unreadable(format!(
                    "too large: {} bytes, cap {}",
                    opened.len(),
                    MAX_CURSOR_FILE_BYTES
                ))),
            )
        }
        Ok(_) => {}
        Err(e) => return (Cursor::default(), Some(cannot_read(&e))),
    }
    // The bounded read keeps the allocation capped even if the file
    // grows between the checks above and this read; the extra byte is
    // how an over-cap read is told apart from a file exactly at the cap.
    let mut bytes = Vec::new();
    if let Err(e) = (&mut file)
        .take(MAX_CURSOR_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
    {
        return (Cursor::default(), Some(cannot_read(&e)));
    }
    if bytes.len() as u64 > MAX_CURSOR_FILE_BYTES {
        return (
            Cursor::default(),
            Some(unreadable(format!(
                "too large: {} bytes, cap {}",
                bytes.len(),
                MAX_CURSOR_FILE_BYTES
            ))),
        );
    }
    let text = match String::from_utf8(bytes) {
        Ok(text) => text,
        Err(e) => {
            return (
                Cursor::default(),
                Some(format!(
                    "cannot read {}: {}",
                    display_safe(&cursor_file.display().to_string(), false),
                    display_safe(&e.to_string(), false)
                )),
            )
        }
    };
    // Fast path: `save_cursor` writes the two long-named fields one per line,
    // so the common cursor is read without a JSON tree. Anything else (a
    // hand-edited file, a cursor from an older mx) falls through to the parser.
    let cursor = parse_cursor_file(&text).or_else(|| {
        let parsed = Json::parse(&text)
            .ok()
            .filter(|value| value.as_object().is_some());
        parsed.and_then(|value| {
            let obj = value.as_object()?;
            let field = |key: &str| {
                obj.iter()
                    .find(|(k, _)| k == key)
                    .map(|(_, v)| v)
                    .and_then(Json::as_u64)
            };
            Some(Cursor {
                byte_offset: field("byte_offset")?,
                last_line: field("last_line").unwrap_or(0),
            })
        })
    });
    match cursor {
        Some(cursor) => (cursor, None),
        None => (
            Cursor::default(),
            Some(format!(
                "{}: unreadable {} cursor, reading from the start",
                display_safe(&cursor_file.display().to_string(), false),
                label
            )),
        ),
    }
}

/// The pretty shape `save_cursor` writes, read without a JSON tree:
/// `{\n  "byte_offset": N,\n  "last_line": M\n}\n`. `byte_offset` is
/// mandatory and `last_line` defaults to 0, exactly as in the slow path.
fn parse_cursor_file(text: &str) -> Option<Cursor> {
    let mut offset = None;
    let mut line = None;
    for row in text.lines() {
        let row = row.trim();
        if let Some(rest) = row.strip_prefix("\"byte_offset\":") {
            offset = Some(rest.trim().trim_end_matches(',').parse().ok()?);
        } else if let Some(rest) = row.strip_prefix("\"last_line\":") {
            line = Some(rest.trim().trim_end_matches(',').parse().ok()?);
        }
    }
    Some(Cursor {
        byte_offset: offset?,
        last_line: line.unwrap_or(0),
    })
}

pub(super) fn save_cursor(root: &Path, cursor_file: &Path, cursor: Cursor) -> Result<(), String> {
    save_cursor_inner(root, cursor_file, cursor, false)
}

/// Save a cursor computed after the reader detected a generation reset:
/// the channel was truncated or rotated (the stored offset sits past the
/// fresh file's EOF, so `read_channel` restarted from zero) or the caller
/// explicitly replayed the current file with `--reset`. The new cursor
/// primes over the monotone guard in `save_cursor_inner`: the persisted
/// offset belongs to the previous generation, and keeping
/// `existing.max(cursor)` there would leave it past EOF forever,
/// replaying the new file's lines on every read until it grew past the
/// phantom offset again.
pub(super) fn save_cursor_after_generation_reset(
    root: &Path,
    cursor_file: &Path,
    cursor: Cursor,
) -> Result<(), String> {
    save_cursor_inner(root, cursor_file, cursor, true)
}

fn save_cursor_inner(
    root: &Path,
    cursor_file: &Path,
    cursor: Cursor,
    generation_reset: bool,
) -> Result<(), String> {
    registry::ensure_state(root)?;
    // Monotone, unless `generation_reset`: the persisted cursor never
    // moves backward within a generation. The scan in `read_channel`
    // runs lock-free, so a slow reader can load an old (smaller) cursor,
    // finish after a faster one, and try to write its smaller offset -
    // which would rewind the cursor and replay lines. Re-read the current
    // cursor here, under the registry lock the caller holds, and keep
    // whichever is further along (`Cursor` orders by `byte_offset` then
    // `last_line`). This makes the save the second, still-serialized half
    // of the RMW. A generation reset bypasses the guard entirely: see
    // `save_cursor_after_generation_reset`.
    let cursor = if generation_reset {
        cursor
    } else {
        let (existing, _warning) = load_cursor(cursor_file, "");
        existing.max(cursor)
    };
    let text = format!(
        "{{\n  \"byte_offset\": {},\n  \"last_line\": {}\n}}\n",
        cursor.byte_offset, cursor.last_line
    );
    atomic_write(cursor_file, &text).map_err(|e| {
        format!(
            "cannot write {}: {}",
            display_safe(&cursor_file.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })
}
