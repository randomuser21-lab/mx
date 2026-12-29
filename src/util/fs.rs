//! Directory creation and atomic file writes.

use super::id::random_id;
use super::sanitize::display_safe;
use std::fs;
use std::path::Path;

/// `O_NOFOLLOW`: refuse to follow a symlink planted at a path mx owns.
///
/// The crate stays zero-dependency (no `libc`), so the flag is spelled here —
/// and it is **not** one number: the kernel's asm-generic value is `00400000`
/// (x86, riscv, s390x, loongarch64), while arm, aarch64, powerpc and m68k
/// override it with `00100000`. The wrong value is a different, harmless flag
/// (`O_LARGEFILE`), so the symlink guard becomes a silent no-op: a planted link
/// is followed instead of refused. One definition, one place to get it wrong.
/// Exotic layouts (mips, sparc, alpha) differ in one of the two flags here and
/// are not covered.
#[cfg(any(
    target_arch = "arm",
    target_arch = "aarch64",
    target_arch = "powerpc",
    target_arch = "powerpc64",
    target_arch = "m68k"
))]
pub(crate) const O_NOFOLLOW: i32 = 0o100_000;
#[cfg(not(any(
    target_arch = "arm",
    target_arch = "aarch64",
    target_arch = "powerpc",
    target_arch = "powerpc64",
    target_arch = "m68k"
)))]
pub(crate) const O_NOFOLLOW: i32 = 0o400_000;

/// `O_NONBLOCK` (`00004000` on every architecture mx supports): keeps an open
/// of something substituted for a regular file — a FIFO — from blocking before
/// the caller's `fstat` can refuse it. No effect on reads from a regular file.
pub(crate) const O_NONBLOCK: i32 = 0o4_000;

/// Open a file a worker could have replaced, for reading: never through a
/// symlink, never blocking on a FIFO, and only when the opened inode itself is
/// a regular file. The metadata is the opened inode's.
pub(crate) fn open_regular(path: &Path) -> std::io::Result<(fs::File, fs::Metadata)> {
    use std::os::unix::fs::OpenOptionsExt as _;
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(O_NOFOLLOW | O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    Ok((file, meta))
}

/// Create the state home as 0700 when `path` lies under it and it is missing.
///
/// Records, messages and objectives below it are created with the default
/// modes, so the one directory above them all is what keeps other accounts
/// out. Best effort: the `create_dir_all` that follows reports a real failure.
fn create_private_state_home(path: &Path) {
    use std::os::unix::fs::DirBuilderExt as _;
    let home = super::paths::state_home();
    if !path.starts_with(&home) || fs::symlink_metadata(&home).is_ok() {
        return;
    }
    if let Some(parent) = home.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::DirBuilder::new().mode(0o700).create(&home);
}

/// Close an existing state home to other accounts, once per process.
///
/// Only the default `~/.mx`, when it is a real directory this user owns: a
/// `MX_STATE_HOME` can name a directory that is shared on purpose, whose mode
/// is not mx's to change.
fn tighten_default_state_home() {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
    static DONE: std::sync::Once = std::sync::Once::new();
    DONE.call_once(|| {
        if std::env::var_os("MX_STATE_HOME").is_some_and(|v| !v.is_empty()) {
            return;
        }
        let home = super::paths::state_home();
        if let Ok(meta) = fs::symlink_metadata(&home) {
            let mode = meta.permissions().mode() & 0o7777;
            if meta.is_dir() && meta.uid() == super::paths::uid() && mode & 0o077 != 0 {
                let _ = fs::set_permissions(&home, fs::Permissions::from_mode(mode & !0o077));
            }
        }
    });
}

pub(crate) fn ensure_dir(path: &Path) -> std::io::Result<()> {
    tighten_default_state_home();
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
        Err(_) => {
            create_private_state_home(path);
            fs::create_dir_all(path)
        }
    }
}

/// The start of every temp name `atomic_write` creates beside `path`:
/// `<file name>.tmp.`, followed by `<pid>.<random>`. The writer and the sweep
/// share it, so the sweep finds exactly what the writer leaves.
fn temp_prefix(path: &Path) -> Option<std::ffi::OsString> {
    let mut name = path.file_name()?.to_owned();
    name.push(".tmp.");
    Some(name)
}

pub(crate) fn atomic_write(path: &Path, content: &str) -> std::io::Result<()> {
    atomic_write_durable(path, content, true)
}

/// Remove this file's abandoned temporaries, best effort.
///
/// A temp is abandoned only when it is old: an in-flight write is renamed
/// within milliseconds, so anything older than a minute is the residue of a
/// killed process. Best effort by design — a sweep that fails must never fail
/// the write it follows.
fn sweep_stale_temps(path: &Path) {
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, SystemTime};
    static LAST_DIR_SWEEP: OnceLock<Mutex<std::collections::HashMap<std::path::PathBuf, u64>>> =
        OnceLock::new();
    let (Some(dir), Some(prefix)) = (path.parent(), temp_prefix(path)) else {
        return;
    };
    let Some(prefix) = prefix.to_str() else {
        return;
    };
    // Every record/status/cursor write used to scan the whole directory for
    // stale temps. Sweep each directory at most once per interval instead;
    // the first write still cleans residue from a crashed writer.
    let now_secs = crate::util::now_secs();
    let map = LAST_DIR_SWEEP.get_or_init(|| Mutex::new(std::collections::HashMap::new()));
    if let Ok(mut guard) = map.lock() {
        let recent = guard
            .get(dir)
            .is_some_and(|last| now_secs < last.saturating_add(5));
        if recent {
            return;
        }
        guard.insert(dir.to_path_buf(), now_secs);
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let now = SystemTime::now();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !name.starts_with(prefix) {
            continue;
        }
        let Ok(modified) = entry.metadata().and_then(|meta| meta.modified()) else {
            continue;
        };
        if now
            .duration_since(modified)
            .is_ok_and(|age| age > Duration::from_secs(60))
        {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// Write `content` to `path` atomically. When `durable` is true the temp file
/// and the parent directory are `sync_all`ed so a crash leaves either the old
/// or the new state; callers that only need atomicity (not crash durability)
/// pass `false` and skip the two fsyncs.
pub(crate) fn atomic_write_durable(
    path: &Path,
    content: &str,
    durable: bool,
) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    const MAX_ATTEMPTS: usize = 16;
    // A unique temp name keeps concurrent mx processes from writing the same
    // file. sync_all means a crash leaves either the old or the new state.
    // The temp is created with `create_new` (O_EXCL): a symlink pre-planted
    // at the guessed temp name is refused instead of followed and truncated
    // by the old `create(true).truncate(true)`. A name collision (planted or
    // merely unlucky, now that `random_id` carries 64 random bits plus a
    // per-process counter) retries with a fresh name; any other open error
    // is returned as before.
    let prefix = temp_prefix(path).ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "path has no file name")
    })?;
    let mode = fs::metadata(path).ok().map(|m| m.permissions());
    let mut last_exists: Option<std::io::Error> = None;
    for _attempt in 0..MAX_ATTEMPTS {
        let mut tmp_name = prefix.clone();
        tmp_name.push(format!("{}.{}", std::process::id(), random_id()));
        let tmp = path.with_file_name(tmp_name);
        // Create the temp with the target's mode up front, so the common case
        // needs no follow-up `set_permissions` (the umask can still clear bits,
        // handled below only when the result actually differs).
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        if let Some(mode) = &mode {
            opts.mode(mode.mode());
        }
        let mut file = match opts.open(&tmp) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                last_exists = Some(e);
                continue;
            }
            Err(e) => return Err(e),
        };
        let result = (|| -> std::io::Result<()> {
            if let Some(mode) = &mode {
                // A 0600 file (provider keys live in some of these) must not widen
                // to 0644 just because mx rewrote it. Only correct the mode when the
                // created file (after umask) actually differs from the target's.
                let created = fs::metadata(&tmp).map_or(0, |m| m.permissions().mode());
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
        // A crash between create and rename leaves a `.tmp.<pid>.<id>` sibling
        // behind for ever. The record store sweeps its own directory, but
        // objectives/, approvals/ and locks/<name>/ are written through this
        // same primitive and nothing ever looked at them (audit state §2.5):
        // sweeping where the write happens covers every directory at once.
        sweep_stale_temps(path);
        if durable {
            if let Some(parent) = path.parent() {
                if let Ok(dir) = fs::File::open(parent) {
                    let _ = dir.sync_all();
                }
            }
        }
        return Ok(());
    }
    Err(last_exists.unwrap_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            format!(
                "cannot create a unique temp file next to {}",
                display_safe(&path.display().to_string(), false)
            ),
        )
    }))
}
