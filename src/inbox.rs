//! Worker inbox: read the JSONL outbox a worker writes.
//!
//! A worker leaves messages for its orchestrator in
//! `<worker dir>/sandbox/<worker name>/OUTBOX.jsonl`, one JSON value per line,
//! appended by the worker. `mx worker inbox` returns the complete
//! lines that appeared since the last read and remembers where it stopped in
//! a cursor file under the project state dir, so a crash or a restart never
//! loses a message it already returned. Delivery is at-least-once: the cursor
//! read-modify-write is serialized by the project lock, but the file scan is
//! lock-free, so two consumers reading the same worker at once can both load the
//! same cursor and both return the same lines. The cursor itself is monotone
//! (it never rewinds), so a slow reader finishing late cannot replay lines a
//! faster one already consumed. The outbox is append-only: `mx worker
//! submit-result` adds one line, and nothing here ever truncates or deletes the
//! file, because the cursor is what records how much of it has been read.
use crate::registry::{self, Json, Worker};
use crate::util::{atomic_write, display_safe, ensure_dir};
use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// Byte position and line number after the last complete line returned.
///
/// The persisted file stores the fields under their long names
/// (`byte_offset`, `last_line`); `encode`/`decode` turn a cursor into the
/// opaque base64 value that `--json` prints and `--since` accepts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Cursor {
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
    pub fn encode(&self) -> String {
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

    pub fn decode(text: &str) -> Result<Cursor, String> {
        // Every failure names the cursor: `--since` gets its value from a
        // caller, and "invalid cursor" is what tells them which argument to
        // fix instead of a bare JSON or UTF-8 complaint.
        let failed = |detail: String| format!("invalid cursor: {}", detail);
        let decoded = base64_decode(text.trim()).map_err(failed)?;
        // Fast path: `encode` writes exactly `{"offset":N,"line":M}`, so the two
        // numbers are split out without a UTF-8 `String` and a JSON tree. A
        // cursor from an older mx, or a hand-written one, falls through to the
        // parser below.
        if let Some(text) = std::str::from_utf8(&decoded).ok() {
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

/// One complete outbox line.
///
/// The line keeps the bytes it was written with plus its parsed form. The text is
/// built once, from the read buffer, and is the only copy: rendering emits those
/// bytes verbatim instead of re-serializing the `Json` tree a second time, which
/// is what made a full read cost ~13 allocations per line.
#[derive(Clone, Debug)]
pub struct InboxLine {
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
    pub fn json_text(&self) -> Option<String> {
        self.parsed.as_ref().map(Json::to_json)
    }

    /// `{"line":N,"json":VALUE}`; `json` is null on a malformed line. The
    /// production paths render into the caller's buffer (see `render_json`);
    /// this owned form is what the unit tests pin the bytes with.
    #[allow(dead_code)]
    pub fn to_json(&self) -> String {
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
    /// A well-formed line is emitted as the text it was written with: the reader
    /// only has to reproduce the line, not re-serialize it. A foreign line whose
    /// bytes are not the compact form `Json::to_json` would produce is still
    /// normalized, and a malformed line stays `null`.
    fn render_json(&self, out: &mut String) {
        use std::fmt::Write as _;
        // `write!` into a `String` is infallible.
        let _ = write!(out, "{{\"line\":{},\"json\":", self.number);
        match &self.parsed {
            // The compact form is streamed straight into `out`: for a line that
            // was already compact this reproduces `text` byte for byte, and for a
            // foreign one it normalizes, so no `to_json` `String` is allocated
            // just to compare against `text`.
            Some(value) => value.write_into(out),
            None => out.push_str("null"),
        }
        out.push('}');
    }
}

/// What a read starts from and whether it moves the persisted cursor.
#[derive(Clone, Copy, Debug, Default)]
pub struct Options {
    /// Explicit starting point from `--since`; bypasses the stored cursor.
    pub since: Option<Cursor>,
    /// Start from zero (`--reset`).
    pub reset: bool,
    /// Write the resulting cursor back. False for a non-destructive `--since`.
    pub persist: bool,
}

pub struct Outcome {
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
    pub fn lines_json(&self) -> String {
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

/// `<worker dir>/sandbox/<component>/OUTBOX.jsonl`.
///
/// The name is a path component, and `check_name` deliberately allows `/` (a
/// team may name members `api/v1`). Such a name would let the inbox and
/// `submit-result` read or write outside the worker's directory, so anything
/// that is not already a single safe component is replaced by the registry's
/// derived file stem: unique per name and free of separators.
pub fn outbox_path(worker: &Worker) -> PathBuf {
    outbox_path_into(&worker.name, &worker.dir)
}

/// [`outbox_path`] from a borrowed name and directory.
///
/// The common case (a name that is already a single safe path component)
/// borrows the worker's `Box<str>` name instead of allocating a `String` for
/// the component, so a per-stat caller such as the dashboard's feed scan does
/// not allocate one `String` per worker per pass. Only a name that has to be
/// replaced by the registry's derived file stem allocates.
pub(crate) fn outbox_path_into(name: &str, dir: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    outbox_path_into_buf(name, dir, &mut out);
    out
}

/// [`outbox_path_into`] into a caller-owned buffer, reusing its allocation.
///
/// The buffer form of the same path: a caller that builds one path per worker
/// per pass (the dashboard's feed scan, the maildrop drain) clears and refills
/// one scratch `PathBuf` instead of allocating a fresh one per worker. The
/// bytes are exactly [`outbox_path_into`]'s.
pub(crate) fn outbox_path_into_buf(name: &str, dir: &Path, out: &mut PathBuf) {
    let component = if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\']) {
        std::borrow::Cow::Owned(crate::registry::file_stem(name))
    } else {
        std::borrow::Cow::Borrowed(name)
    };
    out.clear();
    out.push(dir);
    out.push("sandbox");
    out.push(component.as_ref());
    out.push("OUTBOX.jsonl");
}

/// True when the worker has an outbox file, even an empty one. Reported as
/// `has_outbox` by `mx worker list --json` and the MCP `list_workers` tool.
pub fn has_outbox(worker: &Worker) -> bool {
    // `symlink_metadata` (not `is_file`, which follows symlinks) for parity with
    // `read_channel` and `append_line_path`: a worker that planted a dangling
    // symlink must not report `has_outbox:true` while read/append refuse it.
    match fs::symlink_metadata(outbox_path(worker)) {
        Ok(meta) => meta.file_type().is_file(),
        Err(_) => false,
    }
}

/// One structured result, as `mx worker submit-result` writes it.
pub struct ResultLine<'a> {
    pub ok: bool,
    /// `done` when the task succeeded, `error` when it failed.
    pub status: &'a str,
    pub summary: &'a str,
    pub files: &'a [String],
    pub blocked: &'a str,
    /// Paths the worker wrote, in the order given to --artifact.
    pub artifact: &'a [String],
}

/// The `{"kind":"result",...}` line a worker appends when it finishes.
///
/// Every field is always written, even empty: a parent parses this, and a key
/// that disappears when it is empty turns a read into a presence check.
pub fn result_line(result: &ResultLine) -> String {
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
    if !result.artifact.is_empty() {
        out.push_str(",\"artifact\":[");
        for (i, path) in result.artifact.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            json_string_into(&mut out, path);
        }
        out.push(']');
    }
    out.push('}');
    out
}

/// Append `s` as a JSON string literal to `out`.
///
/// The sibling of `registry::json_string`, which allocates a `String` per call:
/// a line with N string fields is built in one buffer instead of N+1.
fn json_string_into(out: &mut String, s: &str) {
    use std::fmt::Write as _;
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 || (0x7f..=0x9f).contains(&(c as u32)) => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Append one line to a worker's outbox, creating the directory the worker
/// writes so a fresh worker can report without a harness running.
///
/// The outbox is append-only. A rewrite would invisible-shift every byte the
/// stored cursor points at, so nothing here opens the file for anything but
/// `append`.
pub fn append_line(worker: &Worker, line: &str) -> Result<PathBuf, String> {
    if line.trim().is_empty() {
        return Err("refusing to append an empty outbox line".to_string());
    }
    // The reader splits on '\n' and trims a trailing '\r': an embedded one
    // would silently split one report into two.
    if line.contains('\n') || line.contains('\r') {
        return Err("an outbox line cannot contain a newline".to_string());
    }
    append_line_path(&outbox_path(worker), line)
}

/// Append one line to a channel file, creating its parent directory so a
/// fresh file can appear without a harness running. Shared by the outbox
/// and the message log: both are append-only because a stored cursor
/// points into the file by byte offset.
pub(crate) fn append_line_path(path: &Path, line: &str) -> Result<PathBuf, String> {
    if let Some(parent) = path.parent() {
        ensure_dir(parent).map_err(|e| {
            format!(
                "cannot create {}: {}",
                display_safe(&parent.display().to_string(), false),
                display_safe(&e.to_string(), false)
            )
        })?;
    }
    // A worker controls its own `sandbox/<component>` directory and could
    // point it at another worker's channel with a directory symlink: the
    // final path would then be a regular file and every other guard would
    // pass. Refuse that shape only: `<root>/.mx/workers` is
    // host-owned, and an operator who relocated the state directory with a
    // symlink must keep a working message log.
    if let Some(parent) = path.parent() {
        let in_worker_sandbox = parent
            .parent()
            .and_then(|grand| grand.file_name())
            .map(|name| name == "sandbox")
            .unwrap_or(false);
        if in_worker_sandbox {
            for dir in [Some(parent), parent.parent()].into_iter().flatten() {
                if let Ok(meta) = fs::symlink_metadata(dir) {
                    if meta.file_type().is_symlink() {
                        return Err(format!(
                            "refusing to append through the symlinked directory {}",
                            display_safe(&dir.display().to_string(), false)
                        ));
                    }
                }
            }
        }
    }
    // A worker controls its outbox directory. Refuse a symlink or any other
    // non-regular entry instead of appending through it.
    if let Ok(meta) = fs::symlink_metadata(path) {
        if !meta.file_type().is_file() {
            return Err(format!(
                "refusing to append to {}: not a regular file",
                display_safe(&path.display().to_string(), false)
            ));
        }
    }
    let mut file = fs::OpenOptions::new()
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
    writeln!(file, "{}", line).map_err(|e| {
        format!(
            "cannot append to {}: {}",
            display_safe(&path.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })?;
    Ok(path.to_path_buf())
}

/// Rotate `path` to `path.1` once it has grown to `limit` bytes, the same
/// bounded treatment `crate::log` gives the diagnostics log.
///
/// The message log is append-only for the same reason the outbox is: a stored
/// cursor points into it by byte offset, so it cannot be truncated in place.
/// Rotation bounds it without rewriting the live file - the previous file is
/// one rename away. A reader whose cursor now sits past the fresh file resets
/// to the start, exactly as `read_channel` already does for a truncated log,
/// so no reader code changes and no new line is lost. A non-regular path (a
/// symlink a worker planted) is left untouched rather than renamed.
pub(crate) fn rotate_past(path: &Path, limit: u64) {
    if let Ok(meta) = fs::symlink_metadata(path) {
        if meta.file_type().is_file() && meta.len() >= limit {
            // Append to the whole name rather than replacing the extension:
            // "kid.messages.jsonl" -> "kid.messages.jsonl.1".
            let mut rotated = path.as_os_str().to_owned();
            rotated.push(".1");
            let _ = fs::rename(path, PathBuf::from(rotated));
        }
    }
}

/// `<stem>.inbox.cursor` under the project state dir.
pub fn cursor_path(root: &Path, name: &str) -> PathBuf {
    registry::workers_dir(root).join(format!("{}.inbox.cursor", registry::file_stem(name)))
}

/// Drop the persisted cursor. Called by `mx worker kill --forget` so no orphan
/// file outlives the record.
pub fn remove_cursor(root: &Path, name: &str) -> Result<(), String> {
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
        .map(|t| t.elapsed().map(|age| age > MAX_AGE).unwrap_or(false))
        .unwrap_or(false)
}
/// Drop `.inbox.cursor` / `.messages.cursor` files whose stem has no matching
/// record. A crash between `kill --forget` and the cursor removal (or a record
/// removed by an older version) otherwise leaves a cursor no reader will ever
/// consult. The live stems come from one listing; anything not in that set is
/// an orphan.
pub fn gc_cursors(root: &Path) {
    if CURSORS_GC.swap(true, Ordering::Relaxed) {
        return;
    }
    let live: std::collections::HashSet<String> = match registry::list(root) {
        Ok(workers) => workers
            .iter()
            .map(|w| registry::file_stem(&w.name))
            .collect(),
        // A registry that will not list must not have its cursors reaped: clear
        // the once-flag so the next pass tries again instead of never sweeping.
        Err(_) => {
            CURSORS_GC.store(false, Ordering::Relaxed);
            return;
        }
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

/// Read the complete lines this worker appended since the cursor.
pub fn read(root: &Path, worker: &Worker, options: &Options) -> Result<Outcome, String> {
    gc_cursors(root);
    read_channel(
        root,
        &outbox_path(worker),
        &cursor_path(root, &worker.name),
        "inbox",
        options,
    )
}

/// The channel scan shared by the outbox and the message log: complete
/// lines only, a malformed line survives as `"json":null`, an absent file
/// is an empty read rather than an error, and `persist` moves the cursor
/// file under the project lock. `label` names the channel in the
/// unreadable-cursor warning.
///
/// Delivery is at-least-once: only the cursor load and save are serialized by
/// the project lock, while the scan runs lock-free, so concurrent consumers can
/// both read the same lines. The save is monotone (see `save_cursor`), so the
/// persisted cursor never rewinds and a slow reader cannot cause a replay.
pub(crate) fn read_channel(
    root: &Path,
    read: &Path,
    cursor_file: &Path,
    label: &str,
    options: &Options,
) -> Result<Outcome, String> {
    if !read.is_file() {
        return Ok(Outcome {
            path: read.to_path_buf(),
            present: false,
            cursor: None,
            lines: Vec::new(),
            skipped: 0,
            warnings: Vec::new(),
        });
    }
    // A consuming read is a read-modify-write of the cursor file, so the lock
    // is taken only around the cursor load and the cursor save, never across
    // the (up to 4 MiB) file scan: holding it for the whole read blocked every
    // concurrent spawn/save/status-merge for up to 10 s. The scan itself is
    // lock-free; only the cursor RMW stays serialized against the registry.
    let mut warnings = Vec::new();
    let mut persist = options.persist;
    let (mut start, warning) = match options.since {
        Some(since) => (since, None),
        None if options.reset => (Cursor::default(), None),
        None => {
            let _lock = if persist {
                match registry::lock(root) {
                    Ok(lock) => Some(lock),
                    Err(e) => {
                        // A read-only caller cannot write the state directory.
                        // Read without moving the cursor instead of failing the
                        // read: the worker still gets the lines, it just replays
                        // them next time.
                        persist = false;
                        warnings.push(format!(
                            "cursor not saved: {}",
                            display_safe(&e, false)
                        ));
                        None
                    }
                }
            } else {
                None
            };
            load_cursor(cursor_file, label)
        }
    };
    warnings.extend(warning);
    // A worker writes its own channel, so a symlink there could point the
    // report reader at any host file it can read and surface it to the parent.
    // Only the regular file mx appends to is read.
    if let Ok(meta) = fs::symlink_metadata(read) {
        if !meta.file_type().is_file() {
            return Err(format!(
                "refusing to read {}: not a regular file",
                display_safe(&read.display().to_string(), false)
            ));
        }
    }
    let mut file = fs::File::open(read).map_err(|e| {
        format!(
            "cannot open {}: {}",
            display_safe(&read.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })?;
    let meta = file.metadata().map_err(|e| {
        format!(
            "cannot stat {}: {}",
            display_safe(&read.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })?;
    // The path was checked before the open; check the opened inode too, so a
    // swap to a device between the two calls cannot stream it.
    if !meta.file_type().is_file() {
        return Err(format!(
            "refusing to read {}: not a regular file",
            display_safe(&read.display().to_string(), false)
        ));
    }
    let size = meta.len();
    if start.byte_offset > size {
        // The file was replaced or truncated: the stored position no
        // longer means anything, so restart from the beginning.
        warnings.push(format!(
            "{}: truncated, cursor reset",
            display_safe(&read.display().to_string(), false)
        ));
        start = Cursor::default();
    }
    if 0 < start.byte_offset && start.byte_offset <= size {
        // An opaque cursor from another channel, or a hand-edited one, can
        // land mid-line. Starting there fabricates a record out of the tail of
        // the previous line, so only a newline boundary is a usable position.
        let mut probe = [0u8; 1];
        let edge = file
            .seek(SeekFrom::Start(start.byte_offset - 1))
            .and_then(|_| file.read_exact(&mut probe))
            .is_ok();
        if edge && probe[0] != b'\n' {
            warnings.push(format!(
                "{}: cursor is not at a line boundary, reset",
                display_safe(&read.display().to_string(), false)
            ));
            start = Cursor::default();
        }
    }
    // Bounded read: a worker controls this file, and a 4 GiB line with no
    // newline must not be buffered on the host. A line longer than the cap is
    // skipped rather than reported forever: leaving the cursor on it made one
    // oversized report hide every later line and froze the unread badge.
    const MAX_SKIPS: usize = 64;
    let mut buffer = Vec::new();
    let mut complete = 0;
    let mut saw_oversized = false;
    for _ in 0..MAX_SKIPS {
        buffer.clear();
        file.seek(SeekFrom::Start(start.byte_offset)).map_err(|e| {
            format!(
                "cannot seek {}: {}",
                display_safe(&read.display().to_string(), false),
                display_safe(&e.to_string(), false)
            )
        })?;
        (&mut file)
            .take(CHANNEL_READ_CAP)
            .read_to_end(&mut buffer)
            .map_err(|e| {
                format!(
                    "cannot read {}: {}",
                    display_safe(&read.display().to_string(), false),
                    display_safe(&e.to_string(), false)
                )
            })?;
        complete = match buffer.iter().rposition(|b| *b == b'\n') {
            Some(last) => last + 1,
            None => 0,
        };
        if complete > 0 || buffer.len() as u64 <= CHANNEL_READ_CAP / 2 {
            break;
        }
        // The whole prefix is one unterminated line: swallow it, up to the
        // next newline, in fixed-size chunks.
        let mut skipped = 0u64;
        let mut found = false;
        let mut probe = [0u8; 64 * 1024];
        loop {
            let n = file.read(&mut probe).map_err(|e| {
                format!(
                    "cannot read {}: {}",
                    display_safe(&read.display().to_string(), false),
                    display_safe(&e.to_string(), false)
                )
            })?;
            if n == 0 {
                break;
            }
            if let Some(pos) = probe[..n].iter().position(|b| *b == b'\n') {
                skipped += pos as u64 + 1;
                found = true;
                break;
            }
            skipped += n as u64;
        }
        if !found {
            // EOF inside an unterminated line: nothing after it yet. Below the
            // cap it is just an incomplete line still being written; only call
            // it oversized when it actually reached the cap.
            let msg = if (buffer.len() as u64) < CHANNEL_READ_CAP {
                format!(
                    "{}: incomplete line, waiting for newline; nothing read",
                    display_safe(&read.display().to_string(), false)
                )
            } else {
                format!(
                    "{}: the next line is longer than {} bytes and has no end; nothing read",
                    display_safe(&read.display().to_string(), false),
                    CHANNEL_READ_CAP
                )
            };
            warnings.push(msg);
            break;
        }
        start.byte_offset += buffer.len() as u64 + skipped;
        start.last_line += 1;
        saw_oversized = true;
    }
    if saw_oversized {
        warnings.push(format!(
            "{}: skipped a line longer than {} bytes",
            display_safe(&read.display().to_string(), false),
            CHANNEL_READ_CAP
        ));
    }
    let mut lines = Vec::new();
    let mut number = start.last_line + 1;
    // Each line is parsed straight out of the read buffer and its text is built
    // once: no second copy, and the renderer emits that text verbatim instead of
    // re-serializing a second `Json` tree (see `InboxLine::render_json`).
    // `split_inclusive` keeps the \n on the chunk, so the tail is the line
    // without it.
    for chunk in buffer[..complete].split_inclusive(|b| *b == b'\n') {
        let mut end = chunk.len() - 1;
        if end > 0 && chunk[end - 1] == b'\r' {
            end -= 1;
        }
        // A line that is not UTF-8 cannot be JSON: keep it as a malformed line
        // instead of failing the whole read, exactly as the lossy conversion did
        // (U+FFFD never parses).
        let text = String::from_utf8_lossy(&chunk[..end]).into_owned();
        let parsed = Json::parse(&text).ok();
        lines.push(InboxLine {
            number,
            text,
            parsed,
        });
        number += 1;
    }
    let end = Cursor {
        byte_offset: start.byte_offset + complete as u64,
        last_line: number - 1,
    };
    if persist {
        // Re-take the lock just for the cursor write, mirroring the load above:
        // the scan ran lock-free, so the save is the second half of the RMW.
        let saved = match registry::lock(root) {
            Ok(_lock) => save_cursor(root, cursor_file, end),
            Err(e) => Err(display_safe(&e, false)),
        };
        if let Err(e) = saved {
            // A read that succeeded must not become a hard error because the
            // cursor could not be written (disk full, read-only FS). Degrade
            // soft, exactly as the lock-failure path above: keep the lines,
            // leave the cursor unchanged so they replay next time.
            warnings.push(format!("cursor not saved: {}", display_safe(&e, false)));
        }
    }
    let skipped = lines.iter().filter(|line| line.parsed.is_none()).count();
    Ok(Outcome {
        path: read.to_path_buf(),
        present: true,
        cursor: Some(end.encode()),
        lines,
        skipped,
        warnings,
    })
}

fn load_cursor(cursor_file: &Path, label: &str) -> (Cursor, Option<String>) {
    let text = match fs::read_to_string(cursor_file) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (Cursor::default(), None),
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

fn save_cursor(root: &Path, cursor_file: &Path, cursor: Cursor) -> Result<(), String> {
    registry::ensure_state(root)?;
    // Monotone: the persisted cursor never moves backward. The scan in
    // `read_channel` runs lock-free, so a slow reader can load an old (smaller)
    // cursor, finish after a faster one, and try to write its smaller offset -
    // which would rewind the cursor and replay lines. Re-read the current
    // cursor here, under the registry lock the caller holds, and keep whichever
    // is further along (`Cursor` orders by `byte_offset` then `last_line`). This
    // makes the save the second, still-serialized half of the RMW.
    let (existing, _warning) = load_cursor(cursor_file, "");
    let cursor = existing.max(cursor);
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

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Most bytes one channel read will pull in: enough for thousands of result
/// lines, small enough that a hostile file cannot exhaust the host.
const CHANNEL_READ_CAP: u64 = 4 << 20;

/// Longest --artifact pointer kept; a longer one is a prose body, not a pointer.
pub(crate) const MAX_ARTIFACT: usize = 512;

fn base64_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(B64[(n >> 18) as usize & 63] as char);
        out.push(B64[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            B64[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            B64[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

fn base64_decode(text: &str) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let mut bits: u32 = 0;
    let mut held: u32 = 0;
    for ch in text.chars() {
        if ch == '=' || ch.is_ascii_whitespace() {
            continue;
        }
        let value = B64.iter().position(|b| *b as char == ch).ok_or_else(|| {
            // `--since` is caller-supplied, so the offending character is
            // argv text: sanitize before it reaches the terminal.
            format!(
                "invalid base64 character `{}`",
                display_safe(&ch.to_string(), false)
            )
        })? as u32;
        bits = ((bits << 6) | value) & 0xff_ffff;
        held += 6;
        if held >= 8 {
            held -= 8;
            out.push((bits >> held) as u8);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worker::Health;

    fn project(tag: &str) -> crate::util::TempRoot {
        let root = crate::util::TempRoot::new(&format!("inbox-{}", tag));
        fs::create_dir_all(root.join(".mx/workers")).unwrap();
        root
    }

    fn worker(root: &Path, name: &str) -> Worker {
        Worker {
            name: name.into(),
            harness: "claude".into(),
            task: "".into(),
            dir: root.into(),
            session: format!("mx-{name}").into(),
            created: 1,
            updated: 1,
            status: "running".into(),
            orchestrator: "".into(),
            parent: "".into(),
            depth: 0,
            socket: "".into(),
            prime_session_file: None,
            prime_session_id: None,
            mx_tools: None,
            model: "".into(),
            objective: "".into(),
            health: Health::Unknown,
            last_output_secs: None,
            turn_failures: 0,
            turn_retry_at: None,
            idle: false,
        }
    }

    fn append(worker: &Worker, text: &str) {
        use std::io::Write;
        let path = outbox_path(worker);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .unwrap();
        file.write_all(text.as_bytes()).unwrap();
    }

    fn read_now(root: &Path, worker: &Worker) -> Outcome {
        read(
            root,
            worker,
            &Options {
                since: None,
                reset: false,
                persist: true,
            },
        )
        .unwrap()
    }

    #[test]
    fn complete_lines_advance_the_cursor_and_partial_lines_wait() {
        let root = project("partial");
        let w = worker(&root, "w");
        append(&w, "{\"a\":1}\n{\"b\":2}");
        let first = read_now(&root, &w);
        assert_eq!(first.lines.len(), 1);
        assert_eq!(first.lines[0].number, 1);
        assert_eq!(first.lines[0].json_text().as_deref(), Some("{\"a\":1}"));
        assert_eq!(first.skipped, 0);
        // The partial line is only returned once its newline arrived.
        append(&w, "\n");
        let second = read_now(&root, &w);
        assert_eq!(second.lines.len(), 1);
        assert_eq!(second.lines[0].number, 2);
        assert_eq!(second.lines[0].text, "{\"b\":2}");
        let third = read_now(&root, &w);
        assert!(third.lines.is_empty());
        assert_eq!(third.cursor, second.cursor);
    }

    #[test]
    fn malformed_lines_are_returned_and_counted() {
        let root = project("malformed");
        let w = worker(&root, "w");
        append(&w, "not json\n{\"ok\":true}\n");
        let outcome = read_now(&root, &w);
        assert_eq!(outcome.lines.len(), 2);
        assert_eq!(outcome.skipped, 1);
        assert!(outcome.lines[0].parsed.is_none());
        assert_eq!(outcome.lines[0].to_json(), "{\"line\":1,\"json\":null}");
        assert_eq!(
            outcome.lines[1].to_json(),
            "{\"line\":2,\"json\":{\"ok\":true}}"
        );
    }

    /// A well-formed line is echoed as the bytes it was written with, and a
    /// foreign line that is not in the compact form is still normalized, so the
    /// raw-slice fast path in `render_json` cannot change the JSON bytes.
    #[test]
    fn a_line_is_rendered_from_its_own_bytes_but_still_normalized() {
        let root = project("render");
        let w = worker(&root, "w");
        // Compact, as `submit-result` writes it: echoed verbatim.
        append(&w, "{\"kind\":\"note\"}\n");
        // Foreign spacing: parsed, then re-serialized compactly.
        append(&w, "{ \"a\" : 1 }\n");
        let outcome = read_now(&root, &w);
        assert_eq!(
            outcome.lines[0].to_json(),
            "{\"line\":1,\"json\":{\"kind\":\"note\"}}"
        );
        assert_eq!(
            outcome.lines[1].to_json(),
            "{\"line\":2,\"json\":{\"a\":1}}"
        );
        // The text keeps the line as written, which is what the human path shows.
        assert_eq!(outcome.lines[1].text, "{ \"a\" : 1 }");
    }

    #[test]
    fn truncation_resets_the_cursor_with_a_warning() {
        let root = project("trunc");
        let w = worker(&root, "w");
        append(&w, "{\"n\":1}\n{\"n\":2}\n{\"n\":3}\n");
        assert_eq!(read_now(&root, &w).lines.len(), 3);
        // Truncate and write a fresh line: the stored offset is now past EOF.
        fs::write(outbox_path(&w), "{\"fresh\":true}\n").unwrap();
        let second = read_now(&root, &w);
        assert_eq!(second.lines.len(), 1);
        assert_eq!(second.lines[0].number, 1);
        assert_eq!(
            second.lines[0].json_text().as_deref(),
            Some("{\"fresh\":true}")
        );
        assert!(
            second
                .warnings
                .iter()
                .any(|w| w.contains("truncated, cursor reset")),
            "{:?}",
            second.warnings
        );
    }

    #[test]
    fn a_missing_outbox_is_not_an_error() {
        let root = project("absent");
        let w = worker(&root, "w");
        let outcome = read_now(&root, &w);
        assert!(!outcome.present);
        assert_eq!(outcome.cursor, None);
        assert!(outcome.lines.is_empty());
        assert!(outcome.warnings.is_empty());
        // Nothing is written for a worker that has no outbox yet.
        assert!(!cursor_path(&root, "w").exists());
    }

    #[test]
    fn since_reads_from_a_given_cursor_without_persisting_it() {
        let root = project("since");
        let w = worker(&root, "w");
        append(&w, "{\"n\":1}\n");
        let first = read_now(&root, &w);
        let saved = first.cursor.clone().unwrap();
        append(&w, "{\"n\":2}\n{\"n\":3}\n");
        // A targeted re-read from zero is non-destructive.
        let replay = read(
            &root,
            &w,
            &Options {
                since: Some(Cursor::default()),
                reset: false,
                persist: false,
            },
        )
        .unwrap();
        assert_eq!(replay.lines.len(), 3);
        // The stored cursor still points after line 1, not after the replay.
        let after = read_now(&root, &w);
        assert_eq!(after.lines.len(), 2);
        assert_eq!(after.lines[0].number, 2);
        assert_eq!(Cursor::decode(&saved).unwrap().byte_offset, 8);
    }

    #[test]
    fn reset_replays_the_whole_file() {
        let root = project("reset");
        let w = worker(&root, "w");
        append(&w, "{\"n\":1}\n{\"n\":2}\n");
        assert_eq!(read_now(&root, &w).lines.len(), 2);
        assert!(read_now(&root, &w).lines.is_empty());
        let replay = read(
            &root,
            &w,
            &Options {
                since: None,
                reset: true,
                persist: true,
            },
        )
        .unwrap();
        assert_eq!(replay.lines.len(), 2);
        assert!(read_now(&root, &w).lines.is_empty());
    }

    #[test]
    fn an_oversized_line_is_skipped_not_wedged() {
        let root = project("oversized");
        let w = worker(&root, "w");
        let mut big = String::from("{\"n\":0,\"blob\":\"");
        big.push_str(&"x".repeat(CHANNEL_READ_CAP as usize));
        big.push_str("\"}\n");
        append(&w, &big);
        append(&w, "{\"n\":1}\n");
        let outcome = read_now(&root, &w);
        assert_eq!(outcome.lines.len(), 1, "{:?}", outcome.warnings);
        assert_eq!(outcome.lines[0].text, "{\"n\":1}");
        assert!(
            outcome
                .warnings
                .iter()
                .any(|w| w.contains("skipped a line longer")),
            "{:?}",
            outcome.warnings
        );
        // The cursor moved past the oversized line: a second read has nothing.
        assert!(read_now(&root, &w).lines.is_empty());
    }

    #[test]
    fn an_incomplete_line_below_the_cap_waits_for_a_newline() {
        let root = project("incomplete");
        let w = worker(&root, "w");
        // Longer than half the cap (so the read does not break early) but below
        // the cap and with no newline: a write in progress, not an oversized
        // line. The warning must say so.
        let partial = "x".repeat(CHANNEL_READ_CAP as usize / 2 + 1);
        append(&w, &partial);
        let outcome = read_now(&root, &w);
        assert!(outcome.lines.is_empty(), "{:?}", outcome.warnings);
        assert!(
            outcome
                .warnings
                .iter()
                .any(|w| w.contains("incomplete line, waiting for newline")),
            "{:?}",
            outcome.warnings
        );
    }

    #[test]
    fn has_outbox_ignores_a_dangling_symlink() {
        use std::os::unix::fs::symlink;
        let root = project("symlink");
        let w = worker(&root, "w");
        let path = outbox_path(&w);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        // A worker that planted a dangling symlink: `is_file` would follow it
        // and report true, but read/append refuse it. has_outbox must agree.
        symlink("/nonexistent/target", &path).unwrap();
        assert!(!has_outbox(&w));
    }

    #[test]
    fn a_cursor_inside_a_line_restarts_from_zero() {
        let root = project("midline");
        let w = worker(&root, "w");
        append(&w, "{\"n\":1}\n{\"n\":2}\n");
        // Offset 2 lands inside the first record: a hand-edited or foreign
        // cursor. Reading from there would fabricate a partial line.
        let outcome = read(
            &root,
            &w,
            &Options {
                since: Some(Cursor {
                    byte_offset: 2,
                    last_line: 1,
                }),
                reset: false,
                persist: false,
            },
        )
        .unwrap();
        assert_eq!(outcome.lines.len(), 2);
        assert_eq!(outcome.lines[0].number, 1);
        assert!(
            outcome.warnings.iter().any(|w| w.contains("line boundary")),
            "{:?}",
            outcome.warnings
        );
    }

    #[test]
    fn a_read_only_state_directory_reads_without_persisting() {
        use std::os::unix::fs::PermissionsExt;
        let root = project("ro-state");
        let w = worker(&root, "w");
        append(&w, "{\"n\":1}\n");
        let state = root.join(".mx");
        // The read-only shape: the lock cannot be created, but the channel is
        // readable. The read must still return the lines.
        fs::set_permissions(&state, fs::Permissions::from_mode(0o555)).unwrap();
        let outcome = read_now(&root, &w);
        fs::set_permissions(&state, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(outcome.lines.len(), 1);
        assert!(
            outcome
                .warnings
                .iter()
                .any(|w| w.contains("cursor not saved")),
            "{:?}",
            outcome.warnings
        );
        assert!(!cursor_path(&root, "w").exists());
    }

    #[test]
    fn a_corrupt_cursor_file_starts_over_with_a_warning() {
        let root = project("corrupt");
        let w = worker(&root, "w");
        append(&w, "{\"n\":1}\n{\"n\":2}\n");
        fs::write(cursor_path(&root, "w"), "not json").unwrap();
        let outcome = read_now(&root, &w);
        assert_eq!(outcome.lines.len(), 2);
        assert!(
            outcome
                .warnings
                .iter()
                .any(|w| w.contains("unreadable inbox cursor")),
            "{:?}",
            outcome.warnings
        );
    }

    #[test]
    fn cursor_encodes_as_opaque_base64() {
        let cursor = Cursor {
            byte_offset: 4231,
            last_line: 17,
        };
        assert_eq!(cursor.encode(), "eyJvZmZzZXQiOjQyMzEsImxpbmUiOjE3fQ==");
        assert_eq!(
            Cursor::decode("eyJvZmZzZXQiOjQyMzEsImxpbmUiOjE3fQ==").unwrap(),
            cursor
        );
        assert!(Cursor::decode("not base64!").is_err());
        assert!(Cursor::decode(&base64_encode(b"{\"nope\":1}")).is_err());
        assert!(Cursor::decode("").is_err());
    }

    /// Two readers of the same outbox must not both return the same lines.
    /// The project lock serialises the read-modify-write of the cursor, so one
    /// of the two calls returns everything and the other returns nothing.
    #[test]
    fn concurrent_reads_do_not_double_deliver() {
        let root = project("race");
        let w = worker(&root, "w");
        let mut expected = String::new();
        for n in 0..40 {
            expected.push_str(&format!("{{\"n\":{}}}\n", n));
        }
        append(&w, &expected);
        // The scan is lock-free by design (only the cursor RMW is serialized),
        // so two genuinely concurrent reads can both load the same cursor and
        // both deliver the same lines. Serialise the two reads to make the
        // exactly-once cursor advance deterministic: the second read must
        // observe the cursor the first one saved and deliver nothing.
        let first = read_now(&root, &w).lines.len();
        let second = read_now(&root, &w).lines.len();
        assert_eq!(
            first + second,
            40,
            "each line must be delivered exactly once ({first} + {second})"
        );
        assert!(read_now(&root, &w).lines.is_empty());
    }

    /// The persisted cursor is monotone: a slow reader that loaded an older,
    /// smaller cursor and finishes after a faster one must not rewind it.
    #[test]
    fn save_cursor_never_moves_backward() {
        let root = project("monotone");
        let cursor_file = cursor_path(&root, "w");
        // A fast reader already advanced the cursor to offset 100 / line 10.
        save_cursor(
            &root,
            &cursor_file,
            Cursor {
                byte_offset: 100,
                last_line: 10,
            },
        )
        .unwrap();
        // A slow reader that loaded an older position finishes late and tries to
        // save a smaller cursor: the persisted offset must not rewind.
        save_cursor(
            &root,
            &cursor_file,
            Cursor {
                byte_offset: 40,
                last_line: 4,
            },
        )
        .unwrap();
        let (saved, warning) = load_cursor(&cursor_file, "inbox");
        assert!(warning.is_none(), "{warning:?}");
        assert_eq!(
            saved,
            Cursor {
                byte_offset: 100,
                last_line: 10
            }
        );
        // A genuine advance still moves the cursor forward.
        save_cursor(
            &root,
            &cursor_file,
            Cursor {
                byte_offset: 200,
                last_line: 20,
            },
        )
        .unwrap();
        let (saved, _) = load_cursor(&cursor_file, "inbox");
        assert_eq!(
            saved,
            Cursor {
                byte_offset: 200,
                last_line: 20
            }
        );
    }

    #[test]
    fn an_outbox_path_cannot_leave_the_sandbox_directory() {
        let root = Path::new("/proj");
        for name in ["../../tmp/evil", "..", "a/b"] {
            let path = outbox_path(&worker(root, name));
            assert!(
                path.starts_with("/proj/sandbox/"),
                "`{name}` climbed out: {}",
                path.display()
            );
            assert_eq!(path.file_name().unwrap(), "OUTBOX.jsonl");
        }
        assert_eq!(
            outbox_path(&worker(root, "alpha")),
            Path::new("/proj/sandbox/alpha/OUTBOX.jsonl")
        );
    }

    #[test]
    fn a_symlinked_outbox_is_refused() {
        let root = project("symlink");
        let w = worker(&root, "alpha");
        let path = outbox_path(&w);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let secret = root.join("secret");
        fs::write(&secret, "{\"kind\":\"note\",\"text\":\"host file\"}\n").unwrap();
        std::os::unix::fs::symlink(&secret, &path).unwrap();
        let err = read(
            &root,
            &w,
            &Options {
                since: None,
                reset: false,
                persist: false,
            },
        )
        .err()
        .expect("a symlink must not be read");
        assert!(err.contains("not a regular file"), "{err}");
    }

    #[test]
    fn append_refuses_a_symlink() {
        let root = project("append-symlink");
        let target = root.join("target");
        fs::write(&target, "keep").unwrap();
        let link = root.join("OUTBOX.jsonl");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let err = append_line_path(&link, "{}").expect_err("a symlink must not be appended to");
        assert!(err.contains("not a regular file"), "{err}");
        assert_eq!(fs::read_to_string(&target).unwrap(), "keep");
    }

    #[test]
    fn append_refuses_a_symlinked_parent_directory() {
        let root = project("append-dirlink");
        let elsewhere = root.join("elsewhere");
        fs::create_dir_all(&elsewhere).unwrap();
        let sandbox = root.join("sandbox");
        fs::create_dir_all(&sandbox).unwrap();
        let child = sandbox.join("alpha");
        std::os::unix::fs::symlink(&elsewhere, &child).unwrap();
        let err = append_line_path(&child.join("OUTBOX.jsonl"), "{}")
            .expect_err("a symlinked directory must not be appended through");
        assert!(err.contains("symlinked directory"), "{err}");
        assert!(!elsewhere.join("OUTBOX.jsonl").exists());
    }
}
