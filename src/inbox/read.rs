//! The channel scan: read the complete lines appended since the cursor.
//!
//! Shared by the outbox (`read`) and the message log (`read_channel`): complete
//! lines only, a malformed line survives as `"json":null`, an absent file is an
//! empty read rather than an error, and a consuming read is keyed by
//! (emitting worker, reader) -- see [`ReaderKey`](super::ReaderKey).
//!
//! Delivery contract (IN-02, honest version -- at-least-once, never
//! exactly-once):
//!
//! - Each named reader has its own persisted cursor file and its own lock
//!   file, so two parents reading the same worker advance independently and
//!   neither starves the other. The legacy reader keeps the historical
//!   per-worker cursor file (see `cursor_path_for_reader` in `cursor.rs`).
//! - The pending API (`read_pending_for_reader` / `read_channel_pending`)
//!   saves nothing at scan time. It returns a [`PendingRead`] holding the
//!   per-(emitter, reader) flock from the cursor load until the caller
//!   commits or drops it. The caller delivers `pending.outcome` however it
//!   must (print it, hand it on) and only then calls `pending.commit()`:
//!   the save happens after effective delivery, not before. A crash (or a
//!   drop) between delivery and commit replays the lines on the next read
//!   by the same reader -- that replay window is the price of not losing
//!   lines, and it is why no exactly-once promise is made. A crash after
//!   commit cannot replay them; the commit is the caller's acknowledgement
//!   that delivery happened, so committing early reintroduces the loss
//!   window by the caller's own choice.
//! - Concurrent reads by the *same* reader cannot duplicate: the flock is
//!   held across load, scan and (on commit) save, so a second same-reader
//!   read in another thread or process waits, then loads the advanced
//!   cursor and sees only newer lines. Different readers lock different
//!   files and run in parallel. If the lock cannot be taken (read-only
//!   state dir, lock timeout) the read degrades to an unlocked peek with a
//!   `cursor not saved` warning, and duplicates are again possible -- the
//!   old soft-degrade shape, kept deliberately.
//! - The compatibility wrappers (`read`, `read_for_reader`, `read_channel`)
//!   keep their historical signatures and therefore commit before they
//!   return their `Outcome` (legacy reader = `ReaderKey::legacy()`): a
//!   caller killed between that save and acting on the lines loses them
//!   for the default reader. Surfaces that need ack-after-delivery must
//!   move to the pending API (the channel/MCP wave does this next).
//! - Rotation: a persisted cursor also records the channel file's
//!   generation fingerprint (device+inode hash, `cursor.rs`). If the file
//!   was rotated to `<path>.1` and replaced since the reader last read --
//!   even if the fresh file has already grown past the stored offset --
//!   the fingerprint mismatch is detected, the unread tail of `.1` is
//!   drained from the stored offset (its lines keep that generation's
//!   numbers), and the fresh file is then read from its start (numbers
//!   restart, as after a truncation). A second rotation between two reads
//!   overwrites `.1` and loses the middle generation: with a single `.1`
//!   slot that loss is unrecoverable and is not disguised. Legacy cursor
//!   files without a fingerprint keep the old detection (stored offset
//!   past EOF) and drain `.1` only in that already-detected reset case.
//!   Explicit `--since` cursors carry no generation and stay
//!   generation-blind, exactly as before.

use crate::registry::{self, Json, Worker};
use crate::util::display_safe;
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use super::cursor::{
    generation_fingerprint, load_cursor_with_generation, lock_cursor, save_cursor,
    save_cursor_after_generation_reset, save_cursor_after_generation_reset_with_generation,
    save_cursor_with_generation, CursorLockGuard,
};
use super::{
    cursor_path_for_reader, gc_cursors, outbox_path, Cursor, InboxLine, Options, Outcome, ReaderKey,
};

/// Most bytes one channel read will pull in: enough for thousands of result
/// lines, small enough that a hostile file cannot exhaust the host.
pub(crate) const CHANNEL_READ_CAP: u64 = 4 << 20;

/// One scanned-but-not-yet-saved read, plus the lock that serialises its
/// reader. Deliver `outcome`, then call [`PendingRead::commit`]; dropping
/// it without committing saves nothing and the lines replay next time.
/// While a pending read is alive, another consuming read of the same
/// (emitter, reader) pair -- another thread, another process, or a nested
/// call on this thread -- blocks on the pair lock until this read commits
/// or drops (or the lock acquisition degrades after its timeout), so do
/// not nest pending reads of one pair.
pub(crate) struct PendingRead {
    pub(crate) outcome: Outcome,
    commit: Option<PendingCommit>,
}

struct PendingCommit {
    root: PathBuf,
    cursor_file: PathBuf,
    end: Cursor,
    generation: Option<u64>,
    generation_reset: bool,
    _lock: Option<CursorLockGuard>,
}

impl PendingRead {
    /// Save the scanned end cursor now -- after the caller has delivered
    /// `outcome`. Saving is monotone within a generation and primes over
    /// the previous generation after a detected reset, under the
    /// registry lock (the lock order is always cursor-pair lock, then
    /// registry lock). An error means the cursor did not move: the lines
    /// will replay on the next read by this reader. Committing again
    /// after a successful commit is a no-op.
    pub(crate) fn commit(&mut self) -> Result<(), String> {
        let Some(commit) = self.commit.take() else {
            return Ok(());
        };
        save_pending(commit)
    }

    /// Abandon this pending read without saving, returning its outcome.
    /// Equivalent to dropping it, for callers that need the owned value.
    pub(crate) fn into_outcome(self) -> Outcome {
        self.outcome
    }

    /// Compatibility finish: commit immediately, degrading a save failure
    /// to a `cursor not saved` warning on the outcome (the historical
    /// shape), and return the outcome.
    pub(crate) fn finish(mut self) -> Outcome {
        if let Err(e) = self.commit() {
            self.outcome
                .warnings
                .push(format!("cursor not saved: {}", display_safe(&e, false)));
        }
        self.into_outcome()
    }
}

fn save_pending(commit: PendingCommit) -> Result<(), String> {
    let PendingCommit {
        root,
        cursor_file,
        end,
        generation,
        generation_reset,
        _lock,
    } = commit;
    // Briefly take the registry lock for the write itself, as the old
    // save-before-return path did, so a cursor save stays serialized
    // against registry read-modify-writes (spawn, forget seeding). The
    // per-pair flock is already held by the caller-side commit struct
    // being consumed here; lock order is pair lock, then registry lock.
    let _registry_lock = registry::lock(&root)?;
    if generation_reset {
        match generation {
            Some(generation) => save_cursor_after_generation_reset_with_generation(
                &root,
                &cursor_file,
                end,
                Some(generation),
            ),
            None => save_cursor_after_generation_reset(&root, &cursor_file, end),
        }
    } else {
        match generation {
            Some(generation) => {
                save_cursor_with_generation(&root, &cursor_file, end, Some(generation))
            }
            None => save_cursor(&root, &cursor_file, end),
        }
    }
}

/// Read the complete lines this worker appended since the legacy reader's
/// cursor. Compatibility wrapper over [`read_for_reader`] with
/// `ReaderKey::legacy()`; it commits before returning (see the module
/// comment), so new surfaces should prefer the pending per-reader API.
pub(crate) fn read(root: &Path, worker: &Worker, options: &Options) -> Result<Outcome, String> {
    read_for_reader(root, worker, options, &ReaderKey::legacy())
}

/// Read since one named reader's own cursor, committing before returning.
/// Two readers are independent; concurrent reads by the same reader are
/// serialized by that pair's lock and do not duplicate.
pub(crate) fn read_for_reader(
    root: &Path,
    worker: &Worker,
    options: &Options,
    reader: &ReaderKey,
) -> Result<Outcome, String> {
    Ok(read_pending_for_reader(root, worker, options, reader)?.finish())
}

/// Scan since one named reader's cursor without saving anything. The
/// returned [`PendingRead`] holds the pair lock until committed or
/// dropped; deliver its outcome first, then commit (see module comment).
pub(crate) fn read_pending_for_reader(
    root: &Path,
    worker: &Worker,
    options: &Options,
    reader: &ReaderKey,
) -> Result<PendingRead, String> {
    gc_cursors(root);
    read_channel_pending(
        root,
        &outbox_path(worker),
        &cursor_path_for_reader(root, &worker.name, reader),
        "inbox",
        options,
    )
}

/// The channel scan shared by the outbox and the message log, compatibility
/// form: `cursor_file` is the caller's already-resolved cursor file for
/// the reader it means (legacy surfaces pass the historical per-worker
/// path), and the scan commits before returning. See the module comment
/// for the delivery contract.
#[expect(
    dead_code,
    reason = "compatibility surface for legacy channel callers; the pending API supersedes it internally and the channel wave migrates its callers"
)]
pub(crate) fn read_channel(
    root: &Path,
    read_path: &Path,
    cursor_file: &Path,
    label: &str,
    options: &Options,
) -> Result<Outcome, String> {
    Ok(read_channel_pending(root, read_path, cursor_file, label, options)?.finish())
}

/// Pending form of [`read_channel`]: scan complete lines since the cursor
/// in `cursor_file` (or since `options.since` / from zero on `--reset`),
/// save nothing yet, and hold that cursor file's pair lock -- derived from
/// `cursor_file` itself, so the lock is per (channel file, reader) by
/// construction -- until the caller commits or drops the result.
pub(crate) fn read_channel_pending(
    root: &Path,
    read_path: &Path,
    cursor_file: &Path,
    label: &str,
    options: &Options,
) -> Result<PendingRead, String> {
    // A consuming read is a read-modify-write of one reader's cursor file,
    // so that pair's flock is taken before the load and held across the
    // scan until commit/drop. Unlike the old shape (registry lock around
    // load and save only, scan lock-free), no second same-reader scan can
    // start from the same cursor meanwhile. Different cursor files lock
    // different files and proceed in parallel.
    if !read_path.is_file() {
        return Ok(PendingRead {
            outcome: Outcome {
                path: read_path.to_path_buf(),
                present: false,
                cursor: None,
                lines: Vec::new(),
                skipped: 0,
                warnings: Vec::new(),
            },
            commit: None,
        });
    }
    let mut warnings = Vec::new();
    let mut persist = options.persist;
    let mut lock_guard: Option<CursorLockGuard> = None;
    if persist {
        match lock_cursor(root, cursor_file) {
            Ok(guard) => lock_guard = Some(guard),
            Err(e) => {
                // A read-only caller cannot write the state directory.
                // Read without moving the cursor instead of failing the
                // read: the worker still gets the lines, it just replays
                // them next time (and duplicates are possible meanwhile).
                persist = false;
                warnings.push(format!("cursor not saved: {}", display_safe(&e, false)));
            }
        }
    }
    // A `--reset` replay scans the current file generation from zero, so
    // its end cursor primes over any phantom offset from a previous one.
    let from_stored = options.since.is_none() && !options.reset;
    let mut generation_reset = options.reset && options.since.is_none();
    let (mut start, stored_generation, load_warning) = match options.since {
        Some(since) => (since, None, None),
        None if options.reset => (Cursor::default(), None, None),
        None => {
            let (cursor, generation, warning) = load_cursor_with_generation(cursor_file, label);
            (cursor, generation, warning)
        }
    };
    warnings.extend(load_warning);
    // A worker writes its own channel, so a symlink there could point the
    // report reader at any host file it can read and surface it to the parent.
    // Only the regular file mx appends to is read.
    if let Ok(meta) = fs::symlink_metadata(read_path) {
        if !meta.file_type().is_file() {
            return Err(format!(
                "refusing to read {}: not a regular file",
                display_safe(&read_path.display().to_string(), false)
            ));
        }
    }
    let mut file = fs::File::open(read_path).map_err(|e| {
        format!(
            "cannot open {}: {}",
            display_safe(&read_path.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })?;
    let meta = file.metadata().map_err(|e| {
        format!(
            "cannot stat {}: {}",
            display_safe(&read_path.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })?;
    // The path was checked before the open; check the opened inode too, so a
    // swap to a device between the two calls cannot stream it.
    if !meta.file_type().is_file() {
        return Err(format!(
            "refusing to read {}: not a regular file",
            display_safe(&read_path.display().to_string(), false)
        ));
    }
    let size = meta.len();
    let fresh_generation = generation_fingerprint(&meta);
    let generation_mismatch = from_stored
        && stored_generation.is_some()
        && fresh_generation.is_some()
        && stored_generation != fresh_generation;
    let truncated = start.byte_offset > size;
    let mut lines: Vec<InboxLine> = Vec::new();
    if generation_mismatch || truncated {
        // The file was replaced, truncated or rotated: the stored
        // position belongs to the previous generation and no longer
        // means anything, so restart from the beginning and let this
        // reset prime over the monotone save guard -- otherwise the
        // persisted phantom offset would replay the fresh file forever.
        // A fingerprint mismatch proves a rename happened even when the
        // fresh file already grew past the stored offset; a plain
        // truncation keeps the inode and is caught by the size check.
        warnings.push(format!(
            "{}: truncated, cursor reset",
            display_safe(&read_path.display().to_string(), false)
        ));
        generation_reset = true;
        if from_stored {
            lines = drain_rotated_tail(
                read_path,
                start,
                stored_generation,
                generation_mismatch,
                &mut warnings,
            );
        }
        start = Cursor::default();
    } else if 0 < start.byte_offset && start.byte_offset <= size {
        // An opaque cursor from another channel, or a hand-edited one, can
        // land mid-line. Starting there fabricates a record out of the tail of
        // the previous line, so only a newline boundary is a usable position.
        if probe_is_newline(&mut file, start.byte_offset) == Some(false) {
            warnings.push(format!(
                "{}: cursor is not at a line boundary, reset",
                display_safe(&read_path.display().to_string(), false)
            ));
            start = Cursor::default();
            if from_stored {
                // The stored position was unusable; prime the save over
                // it instead of letting the monotone guard keep the
                // phantom offset and replay the file on every read.
                generation_reset = true;
            }
        }
    }
    let scanned = scan_complete_lines(file, read_path, start)?;
    warnings.extend(scanned.warnings);
    lines.extend(scanned.lines);
    let end = scanned.end;
    let skipped = lines.iter().filter(|line| line.parsed.is_none()).count();
    let outcome = Outcome {
        path: read_path.to_path_buf(),
        present: true,
        cursor: Some(end.encode()),
        lines,
        skipped,
        warnings,
    };
    let commit = if persist {
        Some(PendingCommit {
            root: root.to_path_buf(),
            cursor_file: cursor_file.to_path_buf(),
            end,
            generation: fresh_generation,
            generation_reset,
            _lock: lock_guard,
        })
    } else {
        None
    };
    Ok(PendingRead { outcome, commit })
}

/// Whether the byte just before `offset` is a newline: `Some(true)` at a
/// usable line boundary, `Some(false)` mid-line, `None` when the probe
/// itself failed (the scan that follows reports the underlying error).
fn probe_is_newline(file: &mut fs::File, offset: u64) -> Option<bool> {
    if offset == 0 {
        return Some(true);
    }
    let mut probe = [0u8; 1];
    file.seek(SeekFrom::Start(offset - 1))
        .and_then(|_| file.read_exact(&mut probe))
        .ok()?;
    Some(probe[0] == b'\n')
}

/// `<path>.1`, the previous generation `rotate_past` renames aside.
fn rotated_path(read_path: &Path) -> PathBuf {
    let mut rotated = read_path.as_os_str().to_owned();
    rotated.push(".1");
    PathBuf::from(rotated)
}

/// Drain the unread tail of the rotated `.1` generation from `stored`, or
/// nothing. Draining is allowed only when the `.1` file is provably the
/// generation the stored cursor belongs to (its fingerprint equals the
/// stored generation -- a single rotation), or, for a legacy cursor with
/// no fingerprint, in the already-detected reset case (stored offset past
/// the fresh file's EOF). A stale `.1` from an older rotation, or a middle
/// generation overwritten by a second rotation, fails the fingerprint
/// equality and is left alone rather than replayed as duplicates; see the
/// module comment.
fn drain_rotated_tail(
    read_path: &Path,
    stored: Cursor,
    stored_generation: Option<u64>,
    generation_mismatch: bool,
    warnings: &mut Vec<String>,
) -> Vec<InboxLine> {
    let rotated = rotated_path(read_path);
    let Ok(meta) = fs::symlink_metadata(&rotated) else {
        return Vec::new();
    };
    if !meta.file_type().is_file() {
        return Vec::new();
    }
    let rotated_generation = generation_fingerprint(&meta);
    let eligible = if generation_mismatch {
        stored_generation.is_some() && rotated_generation == stored_generation
    } else {
        stored_generation.is_none()
    };
    if !eligible {
        return Vec::new();
    }
    let Ok(mut file) = fs::File::open(&rotated) else {
        return Vec::new();
    };
    let Ok(rotated_meta) = file.metadata() else {
        return Vec::new();
    };
    if !rotated_meta.file_type().is_file() {
        return Vec::new();
    }
    if stored.byte_offset > rotated_meta.len() {
        // The stored position cannot belong to this `.1` layout; skip the
        // tail instead of fabricating lines from a wrong offset.
        return Vec::new();
    }
    let mut drain_start = stored;
    if drain_start.byte_offset > 0
        && probe_is_newline(&mut file, drain_start.byte_offset) == Some(false)
    {
        warnings.push(format!(
            "{}: rotated tail cursor is not at a line boundary, reading it from the start",
            display_safe(&rotated.display().to_string(), false)
        ));
        drain_start = Cursor::default();
    }
    match scan_complete_lines(file, &rotated, drain_start) {
        Ok(scanned) => {
            warnings.extend(scanned.warnings);
            scanned.lines
        }
        Err(e) => {
            warnings.push(e);
            Vec::new()
        }
    }
}

struct Scanned {
    lines: Vec<InboxLine>,
    end: Cursor,
    warnings: Vec<String>,
}

/// Scan the complete lines of one already-opened channel file from
/// `start` (a validated offset: within the file and at a line boundary).
/// Bounded read: a worker controls this file, and a 4 GiB line with no
/// newline must not be buffered on the host. A line longer than the cap is
/// skipped rather than reported forever: leaving the cursor on it made one
/// oversized report hide every later line and froze the unread badge.
fn scan_complete_lines(mut file: fs::File, path: &Path, start: Cursor) -> Result<Scanned, String> {
    const MAX_SKIPS: usize = 64;
    let cannot_read = |e: &std::io::Error| {
        format!(
            "cannot read {}: {}",
            display_safe(&path.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    };
    let mut warnings = Vec::new();
    let mut start = start;
    let mut buffer = Vec::new();
    let mut complete = 0;
    let mut saw_oversized = false;
    for _ in 0..MAX_SKIPS {
        buffer.clear();
        file.seek(SeekFrom::Start(start.byte_offset)).map_err(|e| {
            format!(
                "cannot seek {}: {}",
                display_safe(&path.display().to_string(), false),
                display_safe(&e.to_string(), false)
            )
        })?;
        (&mut file)
            .take(CHANNEL_READ_CAP)
            .read_to_end(&mut buffer)
            .map_err(|e| cannot_read(&e))?;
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
            let n = file.read(&mut probe).map_err(|e| cannot_read(&e))?;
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
                    display_safe(&path.display().to_string(), false)
                )
            } else {
                format!(
                    "{}: the next line is longer than {} bytes and has no end; nothing read",
                    display_safe(&path.display().to_string(), false),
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
            display_safe(&path.display().to_string(), false),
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
    Ok(Scanned {
        lines,
        end,
        warnings,
    })
}
