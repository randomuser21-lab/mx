//! One shared advisory file lock primitive (`flock` with a timeout).

use std::fs;
use std::path::Path;

/// How long [`lock_file`] waits before failing. A plain `flock` waits forever,
/// so one wedged holder would hang every locked write in the project with
/// nothing to kill but the process; ten seconds is far past any healthy holder.
#[cfg(unix)]
const LOCK_TIMEOUT_SECS: u64 = 10;

/// `File::lock` is stable only after Rust 1.89. mx supports 1.85, so bind the
/// one POSIX lock call it needs. The fd stays owned by the guard; closing it
/// releases the lock after the manual unlock in `Drop` for the outermost guard.
#[cfg(unix)]
fn try_flock(file: &fs::File) -> std::io::Result<()> {
    use std::os::unix::io::AsRawFd;
    unsafe extern "C" {
        fn flock(fd: i32, operation: i32) -> i32;
    }
    const LOCK_EX: i32 = 2;
    const LOCK_NB: i32 = 4;
    if unsafe { flock(file.as_raw_fd(), LOCK_EX | LOCK_NB) } == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// Take the lock on `file`, waiting at most [`LOCK_TIMEOUT_SECS`].
#[cfg(unix)]
pub(crate) fn lock_file(file: &fs::File) -> std::io::Result<()> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(LOCK_TIMEOUT_SECS);
    let mut backoff_ms = 5u64;
    loop {
        let Err(error) = try_flock(file) else {
            return Ok(());
        };
        if error.kind() != std::io::ErrorKind::WouldBlock {
            return Err(error);
        }
        if std::time::Instant::now() >= deadline {
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "another mx process holds the registry lock",
            ));
        }
        std::thread::sleep(std::time::Duration::from_millis(backoff_ms));
        backoff_ms = (backoff_ms * 2).min(50);
    }
}

#[cfg(not(unix))]
pub(crate) fn lock_file(_file: &fs::File) -> std::io::Result<()> {
    // RG-06: failing loudly beats locking silently not at all. A no-op
    // here would let every read-modify-write race while looking locked.
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "file lock is not available on non-unix platforms",
    ))
}

/// True while `path` still names the inode behind `file`.
fn still_names(path: &Path, file: &fs::File) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    match (fs::metadata(path), file.metadata()) {
        (Ok(at_path), Ok(opened)) => (at_path.dev(), at_path.ino()) == (opened.dev(), opened.ino()),
        _ => false,
    }
}

/// Open (creating it if needed) and lock the lock file at `path`, for the lock
/// files [`remove_idle_lock`] may delete. The returned file is the guard.
///
/// A waiter can get the lock of a file that was unlinked while it waited, when
/// the next caller would lock a new file at the same path. So the lock only
/// counts once the path is seen to name the locked inode; from then on nobody
/// unlinks it, because [`remove_idle_lock`] needs this very lock.
pub(crate) fn lock_path(path: &Path) -> std::io::Result<fs::File> {
    for _ in 0..16 {
        let file = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(path)?;
        lock_file(&file)?;
        if still_names(path, &file) {
            return Ok(file);
        }
    }
    Err(std::io::Error::other(
        "the lock file kept being replaced while waiting for it",
    ))
}

/// Delete the lock file at `path` unless somebody holds it. Never waits, and
/// is safe only for files that are always taken through [`lock_path`].
pub(crate) fn remove_idle_lock(path: &Path) {
    #[cfg(unix)]
    if let Ok((file, _)) = super::fs::open_regular(path) {
        if try_flock(&file).is_ok() && still_names(path, &file) {
            let _ = fs::remove_file(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_idle_lock_file_is_removed_and_a_held_one_is_kept() {
        let root = crate::util::TempRoot::new("idle-lock");
        let path = root.join("pane.lock");
        let held = lock_path(&path).unwrap();
        remove_idle_lock(&path);
        assert!(path.exists(), "a held lock file must keep its name");
        drop(held);
        // A waiter that opened the file before it was removed must not end up
        // holding a lock nobody else can see.
        let waiter = fs::File::open(&path).unwrap();
        remove_idle_lock(&path);
        assert!(!path.exists());
        lock_file(&waiter).unwrap();
        assert!(!still_names(&path, &waiter));
        assert!(still_names(&path, &lock_path(&path).unwrap()));
    }
}
