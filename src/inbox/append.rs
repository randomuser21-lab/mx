//! Append-only writes to a worker channel, plus bounded rotation.
//!
//! The outbox and the message log are append-only because a stored cursor points
//! into the file by byte offset: a rewrite would shift every byte the cursor
//! records. `rotate_past` bounds a channel by renaming the whole file once it
//! grows past a limit, the same treatment `crate::log` gives the diagnostics log.
//!
//! Appends are hardened (IN-03): the channel is opened without following a
//! final-component symlink (`O_NOFOLLOW`), created with `create_new`
//! (`O_EXCL`) when it does not exist yet, written with a single `write_all`
//! and `sync_all`ed before success is reported - a result line must not be
//! reported durable by `submit-result` and then vanish on power loss. The
//! parent directory is synced too when this append created the file, so the
//! new directory entry itself survives the crash.

use crate::registry::Worker;
use crate::util::{display_safe, ensure_dir, O_NOFOLLOW, O_NONBLOCK};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use super::path::outbox_path;

/// Append one line to a worker's outbox, creating the directory the worker
/// writes so a fresh worker can report without a harness running.
///
/// The outbox is append-only. A rewrite would invisible-shift every byte the
/// stored cursor points at, so nothing here opens the file for anything but
/// `append`.
pub(crate) fn append_line(worker: &Worker, line: &str) -> Result<PathBuf, String> {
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

/// Refuse to append through a symlinked directory inside a worker's sandbox.
///
/// A worker controls its own `sandbox/<component>` directory and could point it
/// at another worker's channel with a directory symlink: the final path would
/// then be a regular file and every other guard would pass. Refuse that shape
/// only: `<root>/.mx/workers` is host-owned, and an operator who relocated the
/// state directory with a symlink must keep a working message log.
///
/// This runs *before* `ensure_dir` as well as after it: `create_dir_all`
/// happily creates the missing leaf through an existing symlinked parent, so a
/// check that only ran afterwards left a real directory outside the sandbox
/// behind on top of the refusal.
pub(crate) fn refuse_symlinked_sandbox_dir(path: &Path) -> Result<(), String> {
    let Some(parent) = path.parent() else {
        return Ok(());
    };
    let in_worker_sandbox = parent
        .parent()
        .and_then(|grand| grand.file_name())
        .is_some_and(|name| name == "sandbox");
    if !in_worker_sandbox {
        return Ok(());
    }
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
    Ok(())
}

/// Append one line to a channel file, creating its parent directory so a
/// fresh file can appear without a harness running. Shared by the outbox
/// and the message log: both are append-only because a stored cursor
/// points into the file by byte offset.
///
/// A file whose last line has no newline (a full disk, a line written by hand)
/// gets it first, so this line cannot be glued onto that fragment.
pub(crate) fn append_line_path(path: &Path, line: &str) -> Result<PathBuf, String> {
    use std::os::unix::fs::OpenOptionsExt as _;
    // Before creating anything: a symlinked parent would make `ensure_dir`
    // build the rest of the path outside the sandbox.
    refuse_symlinked_sandbox_dir(path)?;
    if let Some(parent) = path.parent() {
        ensure_dir(parent).map_err(|e| {
            format!(
                "cannot create {}: {}",
                display_safe(&parent.display().to_string(), false),
                display_safe(&e.to_string(), false)
            )
        })?;
    }
    // Again after it, so a swap between the check and the creation is caught
    // too.
    refuse_symlinked_sandbox_dir(path)?;
    // A worker controls its outbox directory. Refuse a symlink or any other
    // non-regular entry instead of appending through it. This pre-check
    // names the refusal; the `O_NOFOLLOW` open below is what closes the
    // check-then-open race (a swap after this point fails with `ELOOP`
    // instead of being followed), and `O_NONBLOCK` keeps a FIFO swapped in
    // from blocking the open before the `fstat` below can refuse it - the
    // same spelling as the readers in `registry::record_io`.
    if let Ok(meta) = fs::symlink_metadata(path) {
        if !meta.file_type().is_file() {
            return Err(format!(
                "refusing to append to {}: not a regular file",
                display_safe(&path.display().to_string(), false)
            ));
        }
    }
    // `create_new` first: when the channel does not exist yet, `O_EXCL`
    // refuses a dangling symlink planted at the path (it would otherwise
    // create the link target) and tells us this append created the file,
    // which is when the parent directory must be synced as well. An
    // existing regular file falls through to the `O_NOFOLLOW` append open.
    let (mut file, created) = match fs::OpenOptions::new()
        .read(true)
        .append(true)
        .create_new(true)
        .custom_flags(O_NOFOLLOW | O_NONBLOCK)
        .open(path)
    {
        Ok(file) => (file, true),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            let file = fs::OpenOptions::new()
                .read(true)
                .append(true)
                .custom_flags(O_NOFOLLOW | O_NONBLOCK)
                .open(path)
                .map_err(|e| {
                    format!(
                        "cannot open {}: {}",
                        display_safe(&path.display().to_string(), false),
                        display_safe(&e.to_string(), false)
                    )
                })?;
            (file, false)
        }
        Err(e) => {
            return Err(format!(
                "cannot open {}: {}",
                display_safe(&path.display().to_string(), false),
                display_safe(&e.to_string(), false)
            ));
        }
    };
    // Check the opened inode, not just the path: a swap between the
    // pre-check and the open must not stream an append into a device.
    let len = match file.metadata() {
        Ok(meta) if meta.is_file() => meta.len(),
        _ => {
            return Err(format!(
                "refusing to append to {}: not a regular file",
                display_safe(&path.display().to_string(), false)
            ))
        }
    };
    // One `write_all` for line + newline: `writeln!` could split the record
    // across writes, leaving a torn prefix that a concurrent reader would
    // have to treat as a partial line.
    let mut bytes = String::with_capacity(line.len() + 2);
    if ends_mid_line(&file, len) {
        bytes.push('\n');
    }
    bytes.push_str(line);
    bytes.push('\n');
    file.write_all(bytes.as_bytes()).map_err(|e| {
        take_back_torn_append(&file, len, bytes.as_bytes());
        format!(
            "cannot append to {}: {}",
            display_safe(&path.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })?;
    // Durable before success: without this, `submit-result` could report
    // success for a line that only ever reached the page cache.
    file.sync_all().map_err(|e| {
        format!(
            "cannot append to {}: {}",
            display_safe(&path.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })?;
    if created {
        if let Some(parent) = path.parent() {
            if let Ok(dir) = fs::File::open(parent) {
                let _ = dir.sync_all();
            }
        }
    }
    Ok(path.to_path_buf())
}

/// Whether a file of `len` bytes ends in an unterminated line.
fn ends_mid_line(file: &fs::File, len: u64) -> bool {
    use std::os::unix::fs::FileExt as _;
    let mut last = [0u8; 1];
    len > 0 && matches!(file.read_at(&mut last, len - 1), Ok(1)) && last[0] != b'\n'
}

/// Remove what a failed append of `bytes` left after `len`, best effort.
///
/// Only when the tail is exactly a prefix of `bytes`: another writer may have
/// appended meanwhile, and its line must not be cut (the next append then
/// terminates our fragment instead). A newline written first to terminate an
/// older fragment is kept: a reader may already have moved past it.
fn take_back_torn_append(file: &fs::File, len: u64, bytes: &[u8]) {
    use std::os::unix::fs::FileExt as _;
    let Ok(now) = file.metadata().map(|m| m.len()) else {
        return;
    };
    let torn = usize::try_from(now.saturating_sub(len)).unwrap_or(usize::MAX);
    if torn == 0 || torn >= bytes.len() {
        return;
    }
    let mut tail = vec![0u8; torn];
    if file.read_exact_at(&mut tail, len).is_ok() && tail == bytes[..torn] {
        let keep = len + u64::from(bytes[0] == b'\n');
        let _ = file.set_len(keep);
    }
}

/// Rotate `path` to `path.1` once it has grown to `limit` bytes, the same
/// bounded treatment `crate::log` gives the diagnostics log.
///
/// The message log is append-only for the same reason the outbox is: a stored
/// cursor points into it by byte offset, so it cannot be truncated in place.
/// Rotation bounds it without rewriting the live file - the previous file is
/// one rename away. A reader whose stored generation no longer matches drains
/// the unread tail of `.1` and then reads the fresh file from its start (see
/// the delivery contract in `crate::inbox::read`). It is not free: with a
/// single `.1` slot, a second rotation between two reads overwrites the
/// generation the reader was in and its unread tail is lost, and a legacy
/// cursor with no generation is not drained at all. A non-regular path (a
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unterminated_last_line_cannot_swallow_the_next_one() {
        let root = crate::util::TempRoot::new("append-fragment");
        let path = root.join("OUTBOX.jsonl");
        fs::write(&path, "{\"n\":1}\n{\"torn\":").unwrap();
        append_line_path(&path, "{\"n\":2}").unwrap();
        append_line_path(&path, "{\"n\":3}").unwrap();
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "{\"n\":1}\n{\"torn\":\n{\"n\":2}\n{\"n\":3}\n"
        );
    }

    #[test]
    fn a_torn_append_is_taken_back_unless_another_writer_followed() {
        let root = crate::util::TempRoot::new("append-torn");
        let path = root.join("OUTBOX.jsonl");
        let after = |contents: &str, len: u64, bytes: &str| {
            fs::write(&path, contents).unwrap();
            let file = fs::OpenOptions::new()
                .read(true)
                .append(true)
                .open(&path)
                .unwrap();
            take_back_torn_append(&file, len, bytes.as_bytes());
            fs::read_to_string(&path).unwrap()
        };
        assert_eq!(after("one\ntw", 4, "two\n"), "one\n");
        assert_eq!(after("on\ntw", 2, "\ntwo\n"), "on\n");
        assert_eq!(
            after("one\ntwthree\n", 4, "two and more\n"),
            "one\ntwthree\n"
        );
    }
}
