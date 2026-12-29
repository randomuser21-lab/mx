//! The outbox path: `<worker dir>/sandbox/<component>/OUTBOX.jsonl`.
//!
//! The component is a path component, and `check_name` deliberately allows `/`
//! (a team may name members `api/v1`). Anything that is not already a single
//! safe component is replaced by the registry's derived file stem: unique per
//! name and free of separators, so the inbox and `submit-result` cannot read or
//! write outside the worker's directory.
//!
//! Incarnation policy (LC-07): `sandbox/` is the worker's user-visible
//! workspace, so mx never truncates, moves or deletes this file -- it stays
//! on disk for inspection after a forget, predecessor results and all (an
//! unterminated last line gets its newline, nothing else). The
//! incarnation bound is the persisted cursor instead: at forget time it is
//! seeded at this file's EOF (`Cursor::forget_incarnation` in `cursor.rs`,
//! fed by [`outbox_eof_at`]) on the legacy cursor and on every per-reader
//! cursor already on disk, together with the outbox generation fingerprint,
//! so a respawn under the same name and directory reads an empty inbox for
//! every reader who has read before and only ever returns lines its own
//! incarnation appended. The bound is per name+directory+reader: cursors
//! are keyed by name under the project root (one file per reader), and a
//! successor in a different directory simply generation-resets past a
//! stale offset against its own (shorter) file.

use crate::registry::Worker;
use crate::util::{display_safe, open_regular, O_NOFOLLOW, O_NONBLOCK};
use std::fs;
use std::path::{Path, PathBuf};

/// `<worker dir>/sandbox/<component>/OUTBOX.jsonl`, for one worker record.
/// The path itself is built in `util` (see `outbox_path_into` for why).
pub(crate) fn outbox_path(worker: &Worker) -> std::path::PathBuf {
    crate::util::outbox_path_into(&worker.name, &worker.dir)
}

/// [`outbox_path`] into a caller-owned buffer.
pub(crate) fn outbox_path_into_buf(name: &str, dir: &Path, out: &mut PathBuf) {
    crate::util::outbox_path_into_buf(name, dir, out);
}

/// True when the worker has an outbox file, even an empty one. Reported as
/// `has_outbox` by `mx worker list --json`.
pub(crate) fn has_outbox(worker: &Worker) -> bool {
    crate::util::has_outbox_at(&outbox_path(worker))
}

/// The outbox for a name and directory, without a record: the forget path that
/// runs after the record is gone still knows both.
pub(super) fn outbox_path_into_for(name: &str, dir: &Path) -> PathBuf {
    crate::util::outbox_path_into(name, dir)
}

/// `(byte_offset, complete lines)` at this outbox's end, for seeding the
/// incarnation cursor at forget time (LC-07; policy in the module doc).
/// `None` means there is no outbox file to bound. A non-regular entry --
/// the symlink `has_outbox` also refuses -- is an error rather than a seed
/// through a link (see [`open_regular`]), and the line count streams in fixed
/// chunks so a large outbox is never loaded whole to count it.
///
/// The offset is always a line boundary. An outbox that ends mid-line gets the
/// missing newline first: a cursor left inside that line would be reset by the
/// successor's first read, which then replays the whole predecessor inbox.
pub(super) fn outbox_eof_at(name: &str, dir: &Path) -> Result<Option<(u64, u64)>, String> {
    use std::io::Read as _;
    let path = outbox_path_into_for(name, dir);
    let failed = |e: &std::io::Error| {
        format!(
            "cannot seed an inbox cursor from {}: {}",
            display_safe(&path.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    };
    let mut file = match open_regular(&path) {
        Ok((file, _)) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(failed(&e)),
    };
    let mut lines: u64 = 0;
    let mut len: u64 = 0;
    let mut boundary: u64 = 0;
    let mut buf = [0u8; 8192];
    loop {
        let read = file.read(&mut buf).map_err(|e| failed(&e))?;
        if read == 0 {
            break;
        }
        for (i, _) in buf[..read].iter().enumerate().filter(|(_, b)| **b == b'\n') {
            lines += 1;
            boundary = len + i as u64 + 1;
        }
        len += read as u64;
    }
    if boundary < len && terminate_last_line(&path, len) {
        return Ok(Some((len + 1, lines + 1)));
    }
    Ok(Some((boundary, lines)))
}

/// Append the newline the outbox's last line is missing. `false` when it could
/// not be written, or when something else was appended after `len` meanwhile.
fn terminate_last_line(path: &Path, len: u64) -> bool {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    fs::OpenOptions::new()
        .append(true)
        .custom_flags(O_NOFOLLOW | O_NONBLOCK)
        .open(path)
        .is_ok_and(|mut file| {
            let is_len = |file: &fs::File, len| {
                file.metadata()
                    .is_ok_and(|meta| meta.is_file() && meta.len() == len)
            };
            is_len(&file, len) && file.write_all(b"\n").is_ok() && is_len(&file, len + 1)
        })
}
