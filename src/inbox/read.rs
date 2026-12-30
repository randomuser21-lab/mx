//! The channel scan: read the complete lines appended since the cursor.
//!
//! Shared by the outbox and the message log (pending forms below): complete
//! lines only, a malformed line survives as `"json":null`, an absent file is an
//! empty read rather than an error, and a consuming read is keyed by
//! (emitting worker, reader) -- see [`ReaderKey`].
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
//! - There is no commit-before-return convenience wrapper: every surface
//!   goes through the pending API and commits only after delivery, so a
//!   caller killed between delivery and commit replays the lines for its
//!   reader instead of losing them.
//! - Rotation: a persisted cursor also records the channel file's
//!   generation (device+inode hash and creation time, `cursor.rs`). If the file
//!   was rotated to `<path>.1` and replaced since the reader last read --
//!   even if the fresh file has already grown past the stored offset --
//!   the mismatch is detected, the unread tail of `.1` is
//!   drained from the stored offset (its lines keep that generation's
//!   numbers), and the fresh file is then read from its start (numbers
//!   restart, as after a truncation). A second rotation between two reads
//!   overwrites the stored generation: with a single `.1` slot its unread
//!   tail is lost, and a warning says so, but `.1` is then a newer
//!   generation this reader never saw and is read whole. Legacy cursor
//!   files without a fingerprint keep the old detection (stored offset
//!   past EOF) and drain `.1` only in that already-detected reset case.
//!   Explicit `--since` cursors carry no generation and stay
//!   generation-blind, exactly as before.

use crate::registry::{self, result::Stamp, Json, Worker};
use crate::util::{display_safe, open_regular};
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use super::cursor::{
    load_cursor_with_generation, lock_cursor, save_cursor_after_generation_reset_with_generation,
    save_cursor_with_generation, CursorLockGuard, Generation,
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
    generation: Generation,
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
        save_cursor_after_generation_reset_with_generation(
            &root,
            &cursor_file,
            end,
            Some(generation),
        )
    } else {
        save_cursor_with_generation(&root, &cursor_file, end, Some(generation))
    }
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
    let mut pending = read_channel_pending(
        root,
        &outbox_path(worker),
        &cursor_path_for_reader(root, &worker.name, reader),
        "inbox",
        options,
    )?;
    pending
        .outcome
        .warnings
        .extend(foreign_results(root, worker, &pending.outcome.lines));
    Ok(pending)
}

/// Name the result lines that are not about `worker` as it runs now. They are
/// returned all the same, because the outbox is also its history.
fn foreign_results(root: &Path, worker: &Worker, lines: &[InboxLine]) -> Option<String> {
    let stamp = Stamp::of(root, worker);
    let foreign: Vec<String> = lines
        .iter()
        .filter(|line| {
            line.parsed
                .as_ref()
                .is_some_and(|value| stamp.is_foreign_value(value))
        })
        .map(|line| line.number.to_string())
        .collect();
    (!foreign.is_empty()).then(|| {
        format!(
            "{}: line {} of the outbox: a result of an earlier run of this worker, or of another project (see `incarnation` and `project` in the line)",
            display_safe(&worker.name, false),
            foreign.join(", ")
        )
    })
}

/// Scan complete lines since the cursor in `cursor_file` (or since
/// `options.since` / from zero on `--reset`), save nothing yet, and hold
/// that cursor file's pair lock -- derived from `cursor_file` itself, so
/// the lock is per (channel file, reader) by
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
    let stored = start;
    let (mut file, meta) = open_channel(read_path)?;
    let size = meta.len();
    let fresh_generation = Generation::of(&meta);
    let generation_mismatch =
        from_stored && stored_generation.is_some_and(|stored| !stored.is_same(fresh_generation));
    let truncated = start.byte_offset > size;
    let mut lines: Vec<InboxLine> = Vec::new();
    if generation_mismatch || truncated {
        // The file was replaced, truncated or rotated: the stored
        // position belongs to the previous generation and no longer
        // means anything, so restart from the beginning and let this
        // reset prime over the monotone save guard -- otherwise the
        // persisted phantom offset would replay the fresh file forever.
        // A fingerprint mismatch proves a rename happened even when the
        // fresh file already grew past the stored offset. A plain truncation
        // keeps the inode, so it is caught by the size check only while the
        // file is still shorter than the stored offset: a truncate-and-regrow
        // past it -- same dev+ino, no rename -- is undetectable here and is a
        // known gap, not a guarantee.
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
    } else if 0 < start.byte_offset && start.byte_offset < size {
        // An opaque cursor from another channel, or a hand-edited one, can
        // land mid-line. Starting there fabricates a record out of the tail of
        // the previous line, so only a newline boundary is a usable position.
        // A stored position at EOF is exempt (`< size`, not `<=`): there is
        // nothing after it to read.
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
    let scanned = scan_complete_lines(&mut file, read_path, start)?;
    warnings.extend(scanned.warnings);
    // The cursor stops at the last complete line and the rest arrives on the
    // next read. Say so, or a caller cannot tell a full read from a capped one
    // -- the JSON has no field for it, so the warning is the only honest signal.
    if scanned.capped {
        warnings.push(format!(
            "{}: read capped at {} bytes; the remaining lines wait for the next read",
            display_safe(&read_path.display().to_string(), false),
            CHANNEL_READ_CAP
        ));
    }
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
    // Nothing new and nothing to repair: the cursor on disk already says this,
    // so a poll over many quiet workers writes no file.
    let already_saved = from_stored
        && !generation_reset
        && end == stored
        && stored_generation == Some(fresh_generation);
    let commit = if persist && !already_saved {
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

/// Open a channel file for reading.
fn open_channel(read_path: &Path) -> Result<(fs::File, fs::Metadata), String> {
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
    // That check names the refusal; this open is what closes the window for a
    // swap after it.
    open_regular(read_path).map_err(|e| {
        format!(
            "cannot open {}: {}",
            display_safe(&read_path.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })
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

/// Drain the unread part of the rotated `.1` generation, or nothing. It is
/// read from `stored` when it is provably the generation the stored cursor
/// belongs to (a single rotation), or, for a legacy cursor with no generation,
/// in the already-detected reset case (stored offset past the fresh file's
/// EOF). It is read whole when it is provably newer than the stored generation
/// (several rotations). Anything else is a stale `.1` from an older rotation,
/// or one that cannot be ordered, and is left alone rather than replayed as
/// duplicates; see the module comment.
fn drain_rotated_tail(
    read_path: &Path,
    stored: Cursor,
    stored_generation: Option<Generation>,
    generation_mismatch: bool,
    warnings: &mut Vec<String>,
) -> Vec<InboxLine> {
    let rotated = rotated_path(read_path);
    let Ok((mut file, rotated_meta)) = open_regular(&rotated) else {
        return Vec::new();
    };
    let rotated_generation = Generation::of(&rotated_meta);
    let mut stored = stored;
    match stored_generation {
        Some(generation) if generation_mismatch => {
            if rotated_generation.is_newer_than(generation) {
                warnings.push(format!(
                    "{}: rotated more than once since the last read, older unread lines may be lost",
                    display_safe(&read_path.display().to_string(), false)
                ));
                stored = Cursor::default();
            } else if !rotated_generation.is_same(generation) {
                return Vec::new();
            }
        }
        Some(_) => return Vec::new(),
        None => {}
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
    // A `.1` generation can be twice as long as the 4 MiB one scan reads
    // (`MESSAGE_LOG_MAX` is 8 MiB), and this drain is the last chance to see
    // those bytes: the caller commits the *fresh* generation's position right
    // after, so a tail left unread here is never read again. Loop until the
    // scan stops advancing, bounded by the size of the rotated file.
    let mut lines = Vec::new();
    let mut cursor = drain_start;
    let rounds = rotated_meta.len() / CHANNEL_READ_CAP + 2;
    for _ in 0..rounds {
        match scan_complete_lines(&mut file, &rotated, cursor) {
            Ok(scanned) => {
                warnings.extend(scanned.warnings);
                let end = scanned.end;
                let advanced = end.byte_offset > cursor.byte_offset;
                lines.extend(scanned.lines);
                cursor = end;
                if !advanced {
                    break;
                }
            }
            Err(e) => {
                warnings.push(e);
                break;
            }
        }
    }
    lines
}

struct Scanned {
    lines: Vec<InboxLine>,
    end: Cursor,
    /// The read stopped at `CHANNEL_READ_CAP` with bytes left behind it.
    capped: bool,
    warnings: Vec<String>,
}

/// Scan the complete lines of one already-opened channel file from
/// `start` (a validated offset: within the file and at a line boundary).
/// Bounded read: a worker controls this file, and a 4 GiB line with no
/// newline must not be buffered on the host. A line longer than the cap is
/// skipped rather than reported forever: leaving the cursor on it made one
/// oversized report hide every later line and froze the unread badge.
fn scan_complete_lines(file: &mut fs::File, path: &Path, start: Cursor) -> Result<Scanned, String> {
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
        (&mut *file)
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
    // The buffer, not the complete lines in it: the cap almost never falls
    // exactly on a newline.
    let read = buffer.len() as u64;
    let capped = complete > 0
        && read == CHANNEL_READ_CAP
        && file
            .metadata()
            .is_ok_and(|m| m.len() > start.byte_offset + read);
    let mut lines = Vec::new();
    let mut number = start.last_line + 1;
    // Each line is parsed straight out of the read buffer and its text is built
    // once. The text is the human path's copy; `InboxLine::render_json` builds
    // the JSON path from the parsed value instead (see its own comment), so this
    // String is not a second serialization the renderer has to compare against.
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
        capped,
        warnings,
    })
}
