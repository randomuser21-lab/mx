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
//! on disk for inspection after a forget, predecessor results and all. The
//! incarnation bound is the persisted cursor instead: at forget time it is
//! seeded at this file's EOF (`Cursor::forget_incarnation` in `cursor.rs`,
//! fed by [`outbox_eof`]) on the legacy cursor and on every per-reader
//! cursor already on disk, together with the outbox generation fingerprint,
//! so a respawn under the same name and directory reads an empty inbox for
//! every reader who has read before and only ever returns lines its own
//! incarnation appended. The bound is per name+directory+reader: cursors
//! are keyed by name under the project root (one file per reader), and a
//! successor in a different directory simply generation-resets past a
//! stale offset against its own (shorter) file.

use crate::registry::Worker;
use crate::util::display_safe;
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

/// `(byte_offset, complete lines)` at this outbox's EOF, for seeding the
/// incarnation cursor at forget time (LC-07; policy in the module doc).
/// `None` means there is no outbox file to bound. A non-regular entry --
/// the symlink `has_outbox` also refuses -- is an error rather than a seed
/// through a link, and the line count streams in fixed chunks so a large
/// outbox is never loaded whole to count it. The `stat` above cannot close the
/// window on its own, so the open repeats the `O_NOFOLLOW`/`O_NONBLOCK`
/// hardening of `append_line_path` and `registry::record_io`: a worker owns its
/// sandbox and could swap the file for a symlink (seeding from a host file) or
/// a FIFO (blocking the forget) between the two calls.
/// The outbox for a name and directory, without a record: the forget path that
/// runs after the record is gone still knows both.
pub(super) fn outbox_path_into_for(name: &str, dir: &Path) -> PathBuf {
    crate::util::outbox_path_into(name, dir)
}

/// [`outbox_eof`] from a name and a directory.
pub(super) fn outbox_eof_at(name: &str, dir: &Path) -> Result<Option<(u64, u64)>, String> {
    use std::io::Read as _;
    let path = outbox_path_into_for(name, dir);
    let meta = match fs::symlink_metadata(&path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(format!(
                "cannot stat {}: {}",
                display_safe(&path.display().to_string(), false),
                display_safe(&e.to_string(), false)
            ))
        }
    };
    if !meta.file_type().is_file() {
        return Err(format!(
            "refusing to seed an inbox cursor from the non-regular outbox {}",
            display_safe(&path.display().to_string(), false)
        ));
    }
    // Same spelling as `append_line_path` / `registry::record_io` (no `libc`
    // in a zero-dependency crate): `O_NOFOLLOW` (`00400000`) fails the open
    // with `ELOOP` instead of following a swapped-in link, and `O_NONBLOCK`
    // (`00004000`) keeps a swapped-in FIFO from blocking before the inode
    // check below can refuse it.
    use std::os::unix::fs::OpenOptionsExt as _;
    let mut file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(0o400_000 | 0o4_000)
        .open(&path)
        .map_err(|e| {
            format!(
                "cannot read {}: {}",
                display_safe(&path.display().to_string(), false),
                display_safe(&e.to_string(), false)
            )
        })?;
    if !file.metadata().is_ok_and(|m| m.is_file()) {
        return Err(format!(
            "refusing to seed an inbox cursor from the non-regular outbox {}",
            display_safe(&path.display().to_string(), false)
        ));
    }
    let mut lines: u64 = 0;
    let mut buf = [0u8; 8192];
    loop {
        let read = file.read(&mut buf).map_err(|e| {
            format!(
                "cannot read {}: {}",
                display_safe(&path.display().to_string(), false),
                display_safe(&e.to_string(), false)
            )
        })?;
        if read == 0 {
            break;
        }
        lines += buf[..read].iter().filter(|b| **b == b'\n').count() as u64;
    }
    Ok(Some((meta.len(), lines)))
}
