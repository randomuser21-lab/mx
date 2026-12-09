//! The channel scan: read the complete lines appended since the cursor.
//!
//! Shared by the outbox (`read`) and the message log (`read_channel`): complete
//! lines only, a malformed line survives as `"json":null`, an absent file is an
//! empty read rather than an error, and `persist` moves the cursor file under
//! the project lock.
//!
//! Delivery contract (IN-02, assumed and documented - not exactly-once, and
//! no ack-after-delivery protocol is layered on top):
//!
//! - Sequential consuming reads do not replay: a read that loads its cursor
//!   after the previous read saved one sees only newer lines.
//! - Concurrent consumers can both be handed the same lines. Only the cursor
//!   load and save are serialized by the project lock; the scan itself runs
//!   lock-free, so two readers that load the same cursor before either saves
//!   both deliver the same lines. Consumers must tolerate duplicates - this
//!   duplicate window is the at-least-once side of the contract.
//! - The save-before-return window can lose lines. A persisting read saves
//!   the advanced cursor *before* returning its `Outcome` to the caller, so
//!   a process killed (or a caller that dies) between that save and the
//!   caller acting on the lines has already moved the cursor past lines
//!   nobody saw: the next read will not replay them. That is the price of
//!   never replaying after a crash that happens *after* the caller did act,
//!   and it is documented here rather than hidden behind an exactly-once
//!   claim. Closing either window needs an ack-after-delivery protocol
//!   (advance the cursor only once the caller confirms receipt), which the
//!   pull-only inbox deliberately does not have.

use crate::registry::{self, Json, Worker};
use crate::util::display_safe;
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use super::cursor::{load_cursor, save_cursor, save_cursor_after_generation_reset};
use super::{cursor_path, gc_cursors, outbox_path, Cursor, InboxLine, Options, Outcome};

/// Most bytes one channel read will pull in: enough for thousands of result
/// lines, small enough that a hostile file cannot exhaust the host.
pub(crate) const CHANNEL_READ_CAP: u64 = 4 << 20;

/// Read the complete lines this worker appended since the cursor.
pub(crate) fn read(root: &Path, worker: &Worker, options: &Options) -> Result<Outcome, String> {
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
/// Delivery is at-least-once for concurrent consumers and is *not*
/// exactly-once: only the cursor load and save are serialized by the project
/// lock, while the scan runs lock-free, so concurrent consumers can both
/// load the same cursor and both read the same lines (see the module
/// comment). The save is monotone (see `save_cursor`), so the persisted
/// cursor never rewinds and a slow reader cannot cause a replay — except
/// after a detected truncation/rotation, where the generation reset primes
/// over the monotone guard (see `save_cursor_after_generation_reset`), so
/// the fresh file is not replayed forever. When `persist` is set, that save
/// happens before the `Outcome` is returned (the save-before-return window
/// in the module comment): lines in a returned-but-never-acted-on outcome
/// are not replayed by the next read.
pub(crate) fn read_channel(
    root: &Path,
    read: &Path,
    cursor_file: &Path,
    label: &str,
    options: &Options,
) -> Result<Outcome, String> {
    // Bounded read: a worker controls this file, and a 4 GiB line with no
    // newline must not be buffered on the host. A line longer than the cap is
    // skipped rather than reported forever.
    const MAX_SKIPS: usize = 64;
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
    // A `--reset` replay scans the current file generation from zero, so
    // its end cursor primes over any phantom offset from a previous one.
    let mut generation_reset = options.reset && options.since.is_none();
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
                        warnings.push(format!("cursor not saved: {}", display_safe(&e, false)));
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
        // The file was replaced, truncated or rotated: the stored
        // position belongs to the previous generation and no longer
        // means anything, so restart from the beginning and let this
        // reset prime over the monotone save guard — otherwise the
        // persisted phantom offset would replay the fresh file forever.
        warnings.push(format!(
            "{}: truncated, cursor reset",
            display_safe(&read.display().to_string(), false)
        ));
        generation_reset = true;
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
            Ok(_lock) if generation_reset => {
                save_cursor_after_generation_reset(root, cursor_file, end)
            }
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
