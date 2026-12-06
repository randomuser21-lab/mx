//! Directory creation and atomic file writes.

use super::id::random_id;
use super::sanitize::display_safe;
use std::fs;
use std::path::Path;

pub fn ensure_dir(path: &Path) -> std::io::Result<()> {
    match fs::metadata(path) {
        Ok(meta) if meta.is_dir() => Ok(()),
        // `create_dir_all` would fail here too, but the callers treat any
        // Ok as proof of a usable directory. An existing regular file must
        // not pretend to be one.
        Ok(_) => Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            format!(
                "{} exists and is not a directory",
                display_safe(&path.display().to_string(), false)
            ),
        )),
        Err(_) => fs::create_dir_all(path),
    }
}

pub fn atomic_write(path: &Path, content: &str) -> std::io::Result<()> {
    atomic_write_durable(path, content, true)
}

/// Write `content` to `path` atomically. When `durable` is true the temp file
/// and the parent directory are `sync_all`ed so a crash leaves either the old
/// or the new state; callers that only need atomicity (not crash durability)
/// pass `false` and skip the two fsyncs.
pub fn atomic_write_durable(path: &Path, content: &str, durable: bool) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    // A unique temp name keeps concurrent mx processes from writing the same
    // file. sync_all means a crash leaves either the old or the new state.
    let tmp = path.with_extension(format!("tmp.{}.{}", std::process::id(), random_id()));
    let mode = fs::metadata(path).ok().map(|m| m.permissions());
    let result = (|| -> std::io::Result<()> {
        // Create the temp with the target's mode up front, so the common case
        // needs no follow-up `set_permissions` (the umask can still clear bits,
        // handled below only when the result actually differs).
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        if let Some(mode) = &mode {
            opts.mode(mode.mode());
        }
        let mut file = opts.open(&tmp)?;
        if let Some(mode) = &mode {
            // A 0600 file (provider keys live in some of these) must not widen
            // to 0644 just because mx rewrote it. Only correct the mode when the
            // created file (after umask) actually differs from the target's.
            let created = fs::metadata(&tmp)
                .map(|m| m.permissions().mode())
                .unwrap_or(0);
            if created & 0o7777 != mode.mode() & 0o7777 {
                fs::set_permissions(&tmp, mode.clone())?;
            }
        }
        file.write_all(content.as_bytes())?;
        if durable {
            file.sync_all()?;
        }
        fs::rename(&tmp, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result?;
    if durable {
        if let Some(parent) = path.parent() {
            if let Ok(dir) = fs::File::open(parent) {
                let _ = dir.sync_all();
            }
        }
    }
    Ok(())
}
