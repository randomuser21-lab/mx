//! The persisted read cursor: its type, its file format, and the orphan sweep.
//!
//! A cursor records how far a channel has been consumed by one reader (byte
//! offset and line number, plus the channel generation fingerprint described
//! in `read.rs`). It is stored two ways: the pretty file `save_cursor` writes
//! under the project state dir, and the opaque base64 value `--since` /
//! `--json` exchange (which carries only offset and line, never a generation).
//! Cursors are keyed by (emitting worker, [`ReaderKey`]): the legacy reader
//! keeps the historical `<stem>.inbox.cursor` file, every named reader gets
//! `<stem>.inbox.<reader-stem>.cursor`, so two parents reading the same
//! worker advance independent positions. `gc_cursors` reaps cursor files
//! whose worker record is gone.

use crate::registry::{self, Json, Worker};
use crate::util::{atomic_write_durable, display_safe, lock_path, remove_idle_lock};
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

/// Who is reading a channel: the identity a persisted cursor is keyed by,
/// alongside the emitting worker.
///
/// The legacy reader (`None` caller, e.g. a read made before per-reader
/// cursors) deliberately keeps the historical per-worker cursor file, so
/// upgrading moves no existing position. A named reader is the resolved
/// caller worker name (see `ReaderKey::resolved`, which the channel surfaces
/// pass their resolved caller through); an orchestrator with no worker
/// record resolves to the legacy reader. Names are only ever turned into a
/// file component through `registry::file_stem`, so a reader name containing
/// `/` or other separators cannot escape the workers dir.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) struct ReaderKey(Option<String>);

impl ReaderKey {
    /// The default reader: the historical per-worker cursor file.
    pub(crate) fn legacy() -> Self {
        Self::resolved(None)
    }

    /// Resolve a caller identity: `Some(worker)` reads as that worker,
    /// `None` (the orchestrator, or a caller no record owns) reads as the
    /// legacy default reader.
    pub(crate) fn resolved(caller: Option<&str>) -> Self {
        match caller {
            Some(name) if !name.is_empty() => Self(Some(name.to_string())),
            _ => Self(None),
        }
    }

    pub(crate) fn is_legacy(&self) -> bool {
        self.0.is_none()
    }

    /// The filesystem-safe component for this reader, or `None` for legacy.
    pub(crate) fn named_stem(&self) -> Option<String> {
        if self.is_legacy() {
            None
        } else {
            self.0.as_deref().map(registry::file_stem)
        }
    }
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
        Self::forget_incarnation_at(root, &worker.name, &worker.dir)
    }

    /// The same incarnation bound from a name and a directory instead of a
    /// record, for the forget path that has no record left to ask (`kill
    /// --forget` on a name whose record is already gone). The outbox is kept
    /// by policy, so dropping the cursor file there let a same-name successor
    /// replay the predecessor's result lines: the cursor is moved to the EOF
    /// instead, and only dropped when there is no outbox to seed past.
    pub(crate) fn forget_incarnation_at(root: &Path, name: &str, dir: &Path) -> Result<(), String> {
        match super::path::outbox_eof_at(name, dir)? {
            Some((byte_offset, last_line)) => {
                let generation = outbox_generation_at(name, dir);
                Self::seed_cursors(
                    root,
                    name,
                    Cursor {
                        byte_offset,
                        last_line,
                    },
                    generation,
                )
            }
            None => remove_cursor(root, name),
        }
    }

    /// Best-effort variant for a forget that must not fail on a stale outbox
    /// nobody can vouch for: a seeding error is logged and the cursors are
    /// dropped, exactly as the record-less forget did before.
    pub(crate) fn seed_or_drop_cursors(root: &Path, name: &str, dir: &Path) {
        let bound = super::path::outbox_eof_at(name, dir);
        let result = match bound {
            Ok(Some((byte_offset, last_line))) => {
                let generation = outbox_generation_at(name, dir);
                Self::seed_cursors(
                    root,
                    name,
                    Cursor {
                        byte_offset,
                        last_line,
                    },
                    generation,
                )
            }
            Ok(None) => remove_cursor(root, name),
            Err(e) => {
                crate::log::warning("forget", &e);
                remove_cursor(root, name)
            }
        };
        if let Err(e) = result {
            crate::log::warning("forget", &e);
        }
    }

    /// Move the legacy cursor and every per-reader cursor already on disk to
    /// this outbox position. A reader with no cursor file yet cannot be seeded
    /// (forget cannot invent reader identities it has never seen); its first
    /// read after a respawn replays the kept outbox from the start, exactly as
    /// a first-ever read does.
    fn seed_cursors(
        root: &Path,
        name: &str,
        cursor: Cursor,
        generation: Option<Generation>,
    ) -> Result<(), String> {
        save_cursor_after_generation_reset_with_generation(
            root,
            &cursor_path(root, name),
            cursor,
            generation,
        )?;
        let prefix = format!("{}.inbox.", registry::file_stem(name));
        let Ok(entries) = fs::read_dir(registry::workers_dir(root)) else {
            return Ok(());
        };
        for entry in entries.flatten() {
            let file_name = entry.file_name();
            let Some(file_name) = file_name.to_str() else {
                continue;
            };
            if file_name.starts_with(&prefix) && file_name.ends_with(".cursor") {
                save_cursor_after_generation_reset_with_generation(
                    root,
                    &entry.path(),
                    cursor,
                    generation,
                )?;
            }
        }
        Ok(())
    }
}

/// `<stem>.inbox.cursor` under the project state dir: the legacy reader's
/// file, kept byte-for-byte so existing positions survive the upgrade.
pub(super) fn cursor_path(root: &Path, name: &str) -> PathBuf {
    registry::workers_dir(root).join(format!("{}.inbox.cursor", registry::file_stem(name)))
}

/// The cursor file for one (emitting worker, reader) pair:
/// `<stem>.inbox.cursor` for the legacy reader, and
/// `<stem>.inbox.<reader-stem>.cursor` for a named reader. The reader
/// component is the registry file stem of the reader name (slug plus hash),
/// so any resolved caller name maps to one safe file inside the workers dir.
pub(crate) fn cursor_path_for_reader(root: &Path, name: &str, reader: &ReaderKey) -> PathBuf {
    match reader.named_stem() {
        Some(reader_stem) => registry::workers_dir(root).join(format!(
            "{}.inbox.{}.cursor",
            registry::file_stem(name),
            reader_stem
        )),
        None => cursor_path(root, name),
    }
}

/// `<cursor file>.lock`: the flock file serialising one (emitter, reader)
/// pair. It lives next to its cursor so the pair is discoverable (and
/// removable at forget time) from the cursor name alone.
pub(super) fn cursor_lock_path(cursor_file: &Path) -> PathBuf {
    let mut path = cursor_file.as_os_str().to_owned();
    path.push(".lock");
    PathBuf::from(path)
}

/// Held flock guard for one cursor pair. Dropping it (closing the file)
/// releases the lock; there is no explicit unlock to forget.
pub(super) struct CursorLockGuard {
    _file: fs::File,
}

/// Take the per-(emitter, reader) lock. This is the write lock of the
/// pending-read protocol in `read.rs`: held from the cursor load, across
/// the scan, until the caller commits (or drops the pending read), so two
/// concurrent reads by the same reader cannot both deliver the same lines,
/// while different readers lock different files and never block each other.
/// A failure (read-only state dir, lock timeout) is returned for the caller
/// to degrade to an unlocked peek, exactly as the old registry-lock failure
/// path degraded.
pub(super) fn lock_cursor(root: &Path, cursor_file: &Path) -> Result<CursorLockGuard, String> {
    registry::ensure_state(root)?;
    let path = cursor_lock_path(cursor_file);
    let file = lock_path(&path).map_err(|e| {
        format!(
            "cannot lock {}: {}",
            display_safe(&path.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })?;
    Ok(CursorLockGuard { _file: file })
}

/// Which generation of a channel file a cursor belongs to.
///
/// `file` is a hash of the (device, inode) pair: appends and in-place
/// truncation keep it, a rotation rename moves it to `<path>.1`. It is not
/// enough alone, because the inode a rotation frees is often the next one the
/// filesystem hands out: after two rotations the live file can carry the inode
/// of the generation the cursor was in. `born`, the inode's creation time in
/// nanoseconds, tells those apart and also orders generations. It is `None` on
/// a filesystem that does not record it and in a cursor file written before it
/// was saved; then only `file` is compared.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Generation {
    file: u64,
    born: Option<u64>,
}

impl Generation {
    pub(super) fn of(meta: &fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt as _;
        let mut hash = 0xcbf2_9ce4_8422_2325u64;
        for value in [meta.dev(), meta.ino()] {
            hash ^= value;
            hash = hash.wrapping_mul(0x100_0000_01b3);
        }
        let born = meta
            .created()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .and_then(|d| u64::try_from(d.as_nanos()).ok());
        Self { file: hash, born }
    }

    pub(super) fn is_same(self, other: Self) -> bool {
        self.file == other.file
            && match (self.born, other.born) {
                (Some(mine), Some(theirs)) => mine == theirs,
                _ => true,
            }
    }

    /// Known to have been created after `other`; `false` when either creation
    /// time is unknown.
    pub(super) fn is_newer_than(self, other: Self) -> bool {
        matches!((self.born, other.born), (Some(mine), Some(theirs)) if mine > theirs)
    }
}

/// The generation of a kept outbox, from a name and directory. Mirrors what
/// the recording path derives from a `Worker`, for the forget that has no
/// record left to ask.
fn outbox_generation_at(name: &str, dir: &Path) -> Option<Generation> {
    fs::metadata(super::path::outbox_path_into_for(name, dir))
        .ok()
        .map(|meta| Generation::of(&meta))
}

fn remove_cursor_file(path: &Path) -> Result<(), String> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!(
            "cannot remove {}: {}",
            display_safe(&path.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )),
    }
}

/// Drop one reader's persisted cursor (and its lock file).
fn remove_cursor_for_reader(root: &Path, name: &str, reader: &ReaderKey) -> Result<(), String> {
    let path = cursor_path_for_reader(root, name, reader);
    remove_cursor_file(&path)?;
    remove_cursor_file(&cursor_lock_path(&path))
}

/// Drop every persisted cursor of this worker: the legacy reader's file,
/// every named reader's file, and their lock files. Called by
/// `mx worker kill --forget` so no orphan file outlives the record, and by
/// `Cursor::forget_incarnation` when there is no outbox left to seed past.
pub(crate) fn remove_cursor(root: &Path, name: &str) -> Result<(), String> {
    remove_cursor_for_reader(root, name, &ReaderKey::legacy())?;
    let prefix = format!("{}.inbox.", registry::file_stem(name));
    let Ok(entries) = fs::read_dir(registry::workers_dir(root)) else {
        return Ok(());
    };
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let Some(file_name) = file_name.to_str() else {
            continue;
        };
        if file_name.starts_with(&prefix)
            && (file_name.ends_with(".cursor") || file_name.ends_with(".cursor.lock"))
        {
            remove_cursor_file(&entry.path())?;
        }
    }
    Ok(())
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
/// The emitting worker's file stem a channel file name belongs to, for the
/// orphan sweep: `<stem>.inbox.cursor` and `<stem>.inbox.<reader>.cursor`
/// all belong to `<stem>`, likewise for
/// `.messages.`, and so do the message log and its rotated tail
/// (`<stem>.messages.jsonl` / `<stem>.messages.jsonl.1`). File stems contain
/// no `.` (slug, dash, hex hash), so the first `.inbox.` / `.messages.`
/// separator is unambiguous.
fn channel_file_stem(file_name: &str) -> Option<&str> {
    // The log and its rotated tail first: they share the `.messages.`
    // separator with the cursors below, so the whole suffix is stripped
    // instead of searching for the separator. `.1` is tried first, else the
    // live log's shorter suffix would match it and leave a trailing ".1".
    if let Some(stem) = file_name
        .strip_suffix(".messages.jsonl.1")
        .or_else(|| file_name.strip_suffix(".messages.jsonl"))
    {
        return Some(stem);
    }
    // The inbox cursors (`.inbox.cursor`, `.inbox.<reader>.cursor`) are
    // deliberately NOT sweepable, even though they share the shape: at forget
    // time `kill --forget` seeds them at the outbox's EOF so a successor under
    // the same name cannot replay the predecessor's lines (LC-07), and the
    // outbox itself is never deleted. The record is gone by then, so a sweep
    // that treated "no record" as "orphan" would silently un-bound the
    // incarnation after an hour and replay the whole predecessor inbox. The
    // seed files are a few dozen bytes each and a reused name overwrites them;
    // `kill --forget` and `Cursor::forget_incarnation` remove them when the
    // outbox goes away.
    if let Some(stem) = file_name.strip_suffix(".messages.cursor") {
        return Some(stem);
    }
    if let Some(pos) = file_name.find(".messages.") {
        if file_name.ends_with(".cursor") {
            return Some(&file_name[..pos]);
        }
    }
    None
}

/// Drop the message-channel files whose stem has no matching record: the
/// `.messages.cursor` (legacy and per-reader variants) and the message log with
/// its rotated tail, plus idle lock files (cursor `.lock` companions and pane
/// send locks). A crash between `kill --forget` and
/// the file removal (or a record removed by an older version) otherwise leaves
/// host state no reader will ever consult -- a forgotten worker's log costs up
/// to 8 MiB live plus 8 MiB in `.1`. The live stems come from one listing;
/// anything not in that set is an orphan. Scope stays `.mx/workers/`: a
/// worker's `sandbox/` and its `OUTBOX.jsonl` are user-visible workspace mx
/// never truncates or deletes (LC-07), and this sweep leaves the inbox cursors
/// alone because `kill --forget` seeds them as the incarnation bound
/// (see [`channel_file_stem`]).
///
/// Removing a log is not a delivery loss: the at-least-once rule covers
/// readers that exist, and a log whose stem has no record has no possible
/// reader by construction -- the channel surfaces refuse an unknown worker
/// name before they ever open a log. Nothing here can drop a line a worker
/// could still read.
pub(crate) fn gc_cursors(root: &Path) {
    if CURSORS_GC.swap(true, Ordering::Relaxed) {
        return;
    }
    // A transient failure must not disable the sweep for the rest of the
    // process: clear the once-flag so the next pass tries again.
    if !sweep_orphans(root) {
        CURSORS_GC.store(false, Ordering::Relaxed);
    }
}

/// The sweep behind [`gc_cursors`]; `false` when a directory did not list.
fn sweep_orphans(root: &Path) -> bool {
    let Ok(live) = registry::list(root).map(|workers| {
        workers
            .iter()
            .map(|w| registry::file_stem(&w.name))
            .collect::<std::collections::HashSet<String>>()
    }) else {
        // A registry that will not list must not have its cursors reaped.
        return false;
    };
    let dir = registry::workers_dir(root);
    let Ok(entries) = fs::read_dir(&dir) else {
        return false;
    };
    let paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    for path in &paths {
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        // A record that is on disk but will not parse is not in the listing;
        // its worker's log must outlive the repair.
        let is_orphan = |stem: &str| {
            !live.contains(stem) && !registry::may_have_record(&dir, stem) && cursor_is_stale(path)
        };
        if name.ends_with(".cursor.lock") {
            // Unlike an inbox cursor, its lock file bounds nothing.
            if name.split('.').next().is_some_and(is_orphan) {
                remove_idle_lock(path);
            }
        } else if channel_file_stem(name).is_some_and(is_orphan) {
            let _ = fs::remove_file(path);
        }
    }
    // One pane send lock file per session that was ever typed into. The next
    // send creates it again, so an old idle one is only residue.
    let Ok(entries) = fs::read_dir(crate::util::project_state_dir(root).join("send-locks")) else {
        return true;
    };
    for path in entries.flatten().map(|e| e.path()) {
        if cursor_is_stale(&path) {
            remove_idle_lock(&path);
        }
    }
    true
}

/// Most bytes a persisted cursor file may occupy. `save_cursor` writes a
/// few dozen bytes; anything larger is a corrupt or hostile replacement
/// and must fall back to the default cursor instead of being read whole
/// on every inbox pass.
pub(super) const MAX_CURSOR_FILE_BYTES: u64 = 64 * 1024;

pub(super) fn load_cursor(cursor_file: &Path, label: &str) -> (Cursor, Option<String>) {
    let (cursor, _generation, warning) = load_cursor_with_generation(cursor_file, label);
    (cursor, warning)
}

/// Load a persisted cursor together with its channel generation fingerprint
/// (`None` for a cursor file written before generations were recorded, or
/// an unreadable/missing file). The generation is what lets `read.rs`
/// tell an append from a rotation even when the fresh file has already
/// grown past the stored offset; see [`Generation`].
pub(super) fn load_cursor_with_generation(
    cursor_file: &Path,
    label: &str,
) -> (Cursor, Option<Generation>, Option<String>) {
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
            return (Cursor::default(), None, None)
        }
        Err(e) => return (Cursor::default(), None, Some(cannot_read(&e))),
    };
    if !meta.file_type().is_file() {
        return (
            Cursor::default(),
            None,
            Some(unreadable("not a regular file".to_string())),
        );
    }
    if meta.len() > MAX_CURSOR_FILE_BYTES {
        return (
            Cursor::default(),
            None,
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
            return (Cursor::default(), None, None)
        }
        Err(e) => return (Cursor::default(), None, Some(cannot_read(&e))),
    };
    // Re-check the opened inode, so a swap between the stat above and the
    // open (to a device or a huge file) cannot stream past the cap.
    match file.metadata() {
        Ok(opened) if !opened.file_type().is_file() => {
            return (
                Cursor::default(),
                None,
                Some(unreadable("not a regular file".to_string())),
            )
        }
        Ok(opened) if opened.len() > MAX_CURSOR_FILE_BYTES => {
            return (
                Cursor::default(),
                None,
                Some(unreadable(format!(
                    "too large: {} bytes, cap {}",
                    opened.len(),
                    MAX_CURSOR_FILE_BYTES
                ))),
            )
        }
        Ok(_) => {}
        Err(e) => return (Cursor::default(), None, Some(cannot_read(&e))),
    }
    // The bounded read keeps the allocation capped even if the file
    // grows between the checks above and this read; the extra byte is
    // how an over-cap read is told apart from a file exactly at the cap.
    let mut bytes = Vec::new();
    if let Err(e) = (&mut file)
        .take(MAX_CURSOR_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
    {
        return (Cursor::default(), None, Some(cannot_read(&e)));
    }
    if bytes.len() as u64 > MAX_CURSOR_FILE_BYTES {
        return (
            Cursor::default(),
            None,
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
                None,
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
    let parsed = parse_cursor_file(&text).or_else(|| {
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
            let generation = field("generation").map(|file| Generation {
                file,
                born: field("born"),
            });
            Some((
                Cursor {
                    byte_offset: field("byte_offset")?,
                    last_line: field("last_line").unwrap_or(0),
                },
                generation,
            ))
        })
    });
    match parsed {
        Some((cursor, generation)) => (cursor, generation, None),
        None => (
            Cursor::default(),
            None,
            Some(format!(
                "{}: unreadable {} cursor, reading from the start",
                display_safe(&cursor_file.display().to_string(), false),
                label
            )),
        ),
    }
}

/// The pretty shape `save_cursor` writes, read without a JSON tree:
/// `{\n  "byte_offset": N,\n  "last_line": M\n}\n`, with an optional
/// `"generation": G` line (and `"born": B`) after them. `byte_offset` is mandatory and
/// `last_line` defaults to 0, exactly as in the slow path.
fn parse_cursor_file(text: &str) -> Option<(Cursor, Option<Generation>)> {
    let mut offset = None;
    let mut line = None;
    let mut file = None;
    let mut born = None;
    for row in text.lines() {
        let row = row.trim();
        if let Some(rest) = row.strip_prefix("\"byte_offset\":") {
            offset = Some(rest.trim().trim_end_matches(',').parse().ok()?);
        } else if let Some(rest) = row.strip_prefix("\"last_line\":") {
            line = Some(rest.trim().trim_end_matches(',').parse().ok()?);
        } else if let Some(rest) = row.strip_prefix("\"generation\":") {
            file = Some(rest.trim().trim_end_matches(',').parse().ok()?);
        } else if let Some(rest) = row.strip_prefix("\"born\":") {
            born = Some(rest.trim().trim_end_matches(',').parse().ok()?);
        }
    }
    Some((
        Cursor {
            byte_offset: offset?,
            last_line: line.unwrap_or(0),
        },
        file.map(|file| Generation { file, born }),
    ))
}

#[cfg(test)]
pub(super) fn save_cursor(root: &Path, cursor_file: &Path, cursor: Cursor) -> Result<(), String> {
    save_cursor_inner(root, cursor_file, cursor, false, None)
}

/// Save together with the channel generation the cursor belongs to.
pub(super) fn save_cursor_with_generation(
    root: &Path,
    cursor_file: &Path,
    cursor: Cursor,
    generation: Option<Generation>,
) -> Result<(), String> {
    save_cursor_inner(root, cursor_file, cursor, false, generation)
}

/// Save a cursor computed after the reader detected a generation reset:
/// the channel was truncated or rotated (the stored offset sits past the
/// fresh file's EOF, so `read_channel_pending` restarted from zero) or the caller
/// explicitly replayed the current file with `--reset`. The new cursor
/// primes over the monotone guard in `save_cursor_inner`: the persisted
/// offset belongs to the previous generation, and keeping
/// `existing.max(cursor)` there would leave it past EOF forever,
/// replaying the new file's lines on every read until it grew past the
/// phantom offset again.
#[cfg(test)]
pub(super) fn save_cursor_after_generation_reset(
    root: &Path,
    cursor_file: &Path,
    cursor: Cursor,
) -> Result<(), String> {
    save_cursor_inner(root, cursor_file, cursor, true, None)
}

/// Generation-reset save that also records the new channel generation, so
/// the next read of this reader can tell an append from a rotation. The
/// generation proves a rename happened, and it does NOT move when the file is
/// truncated in place, so a channel truncated and regrown past the stored
/// offset is indistinguishable from an append here.
pub(super) fn save_cursor_after_generation_reset_with_generation(
    root: &Path,
    cursor_file: &Path,
    cursor: Cursor,
    generation: Option<Generation>,
) -> Result<(), String> {
    save_cursor_inner(root, cursor_file, cursor, true, generation)
}

fn save_cursor_inner(
    root: &Path,
    cursor_file: &Path,
    cursor: Cursor,
    generation_reset: bool,
    generation: Option<Generation>,
) -> Result<(), String> {
    use std::fmt::Write as _;
    registry::ensure_state(root)?;
    // Monotone, unless `generation_reset`: the persisted cursor never
    // moves backward within a generation. The scan in `read_channel_pending`
    // runs under the per-(emitter, reader) lock (see `lock_cursor`), so the
    // re-read here keeps whichever is further along (`Cursor` orders by
    // `byte_offset` then `last_line`). This makes the save the second,
    // still-serialized half of the RMW. Two writers are outside that lock and
    // the guard does not order them: `Cursor::forget_incarnation` seeds every
    // cursor of the name at the outbox EOF while holding only the registry
    // lock (it cannot take the pair lock there without inverting the lock
    // order), and a reset save primes over the guard by design. Within one
    // generation the guard only ever sees saves that already agree, because
    // the scan and the save hold the pair lock from load to commit. A
    // generation reset bypasses the guard entirely: see
    // `save_cursor_after_generation_reset`.
    let cursor = if generation_reset {
        cursor
    } else {
        let (existing, _warning) = load_cursor(cursor_file, "");
        existing.max(cursor)
    };
    // The generation lines are additive: a reader that does not know them
    // (an older mx) simply ignores the extra fields.
    let mut text = format!(
        "{{\n  \"byte_offset\": {},\n  \"last_line\": {}",
        cursor.byte_offset, cursor.last_line
    );
    // `write!` into a `String` is infallible.
    if let Some(Generation { file, born }) = generation {
        let _ = write!(text, ",\n  \"generation\": {file}");
        if let Some(born) = born {
            let _ = write!(text, ",\n  \"born\": {born}");
        }
    }
    text.push_str("\n}\n");
    atomic_write_durable(cursor_file, &text, false).map_err(|e| {
        format!(
            "cannot write {}: {}",
            display_safe(&cursor_file.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::messages::log_path;
    use crate::registry::save;
    use crate::util::TempRoot;
    use crate::worker::Health;

    fn worker(root: &Path, name: &str) -> Worker {
        Worker {
            incarnation: "".into(),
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
            model: "".into(),
            launch: crate::registry::Launch::default(),
            objective: "".into(),
            health: Health::Unknown,
            last_output_secs: None,
            turn_failures: 0,
            turn_retry_at: None,
            idle: false,
        }
    }

    /// The rotated message log, `<stem>.messages.jsonl.1`.
    fn rotated(path: &Path) -> PathBuf {
        let mut rotated = path.as_os_str().to_owned();
        rotated.push(".1");
        PathBuf::from(rotated)
    }

    /// Age a file past [`cursor_is_stale`]'s one-hour bar, so the sweep can
    /// treat it as an orphan without the test waiting an hour.
    fn backdate(path: &Path) {
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(7200);
        fs::OpenOptions::new()
            .write(true)
            .open(path)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(old))
            .unwrap();
    }

    #[test]
    fn the_sweep_reaps_a_dead_stems_message_logs_and_keeps_a_live_one() {
        let root = TempRoot::new("inbox-gc-log");
        fs::create_dir_all(registry::workers_dir(&root)).unwrap();
        // A live worker: its record exists, so its channel files are not
        // orphans however old they are.
        save(&root, &worker(&root, "live")).unwrap();
        let live_log = log_path(&root, "live");
        fs::write(&live_log, "{\"text\":\"kept\"}\n").unwrap();
        fs::write(rotated(&live_log), "{\"text\":\"kept too\"}\n").unwrap();
        backdate(&live_log);
        backdate(&rotated(&live_log));

        // A stem with no record at all: nothing can ever read its log again,
        // so the live log and its up-to-8-MiB rotated tail are dead weight.
        let gone_log = log_path(&root, "gone");
        fs::write(&gone_log, "{\"text\":\"orphan\"}\n").unwrap();
        fs::write(rotated(&gone_log), "{\"text\":\"rotated orphan\"}\n").unwrap();
        backdate(&gone_log);
        backdate(&rotated(&gone_log));
        // The forgotten worker's sandbox is user-visible workspace: the sweep
        // must never touch it (LC-07), not the outbox either.
        let orphan = worker(&root, "gone");
        let outbox = crate::inbox::outbox_path(&orphan);
        fs::create_dir_all(outbox.parent().unwrap()).unwrap();
        fs::write(&outbox, "{\"summary\":\"mine\"}\n").unwrap();

        // A fresh log of an unlisted stem is *not* swept: a record written
        // after the listing (or by a concurrent spawn) must not be reaped as
        // an orphan.
        let fresh_log = log_path(&root, "fresh");
        fs::write(&fresh_log, "{\"text\":\"racing spawn\"}\n").unwrap();

        // The cursor `kill --forget` seeds at the outbox EOF is the incarnation
        // bound for a successor (LC-07), and the record it belonged to is gone
        // by then: the sweep must not read "no record" as "orphan" here.
        let seed = cursor_path(&root, "gone");
        fs::write(&seed, "{\n  \"byte_offset\": 12,\n  \"last_line\": 1\n}\n").unwrap();
        backdate(&seed);

        // A record that does not parse is not listed, but its worker is not gone.
        let broken_log = log_path(&root, "broken");
        fs::write(&broken_log, "{\"text\":\"kept\"}\n").unwrap();
        backdate(&broken_log);
        let broken = format!("{}.json", registry::file_stem("broken"));
        fs::write(registry::workers_dir(&root).join(broken), "{").unwrap();
        // Lock files: idle and old, for a forgotten reader and an old pane.
        let cursor_lock = cursor_lock_path(&seed);
        let pane_lock =
            crate::util::project_state_dir(&root).join("send-locks/default%09mx-gone.lock");
        fs::create_dir_all(pane_lock.parent().unwrap()).unwrap();
        for lock in [&cursor_lock, &pane_lock] {
            fs::write(lock, "").unwrap();
            backdate(lock);
        }

        // Not `gc_cursors`: that one runs at most once per process.
        assert!(sweep_orphans(&root));

        assert!(broken_log.is_file(), "an unreadable record keeps its log");
        assert!(!cursor_lock.exists() && !pane_lock.exists());
        assert!(live_log.is_file(), "a live worker keeps its log");
        assert!(
            rotated(&live_log).is_file(),
            "a live worker keeps its rotated log"
        );
        assert!(!gone_log.exists(), "a dead stem's log is swept");
        assert!(
            !rotated(&gone_log).exists(),
            "a dead stem's rotated log is swept"
        );
        assert!(outbox.is_file(), "the sandbox outbox is never swept");
        assert!(
            seed.is_file(),
            "the LC-07 incarnation seed outlives the record it was written for"
        );
        assert!(
            fresh_log.is_file(),
            "the one-hour age bar protects a fresh log"
        );
    }
}
