//! One shared advisory file lock primitive (`flock` with a timeout).

use std::fs;

/// How long [`lock_file`] waits before failing. A plain `flock` waits forever,
/// so one wedged holder would hang every locked write in the project with
/// nothing to kill but the process; ten seconds is far past any healthy holder.
#[cfg(unix)]
const LOCK_TIMEOUT_SECS: u64 = 10;

/// `File::lock` is stable only after Rust 1.89. mx supports 1.85, so bind the
/// one POSIX lock call it needs. The fd stays owned by the guard; closing it
/// releases the lock after the manual unlock in `Drop` for the outermost guard.
#[cfg(unix)]
pub(crate) fn lock_file(file: &fs::File) -> std::io::Result<()> {
    use std::os::unix::io::AsRawFd;
    unsafe extern "C" {
        fn flock(fd: i32, operation: i32) -> i32;
    }
    const LOCK_EX: i32 = 2;
    const LOCK_NB: i32 = 4;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(LOCK_TIMEOUT_SECS);
    let mut backoff_ms = 5u64;
    loop {
        let rc = unsafe { flock(file.as_raw_fd(), LOCK_EX | LOCK_NB) };
        if rc == 0 {
            return Ok(());
        }
        let error = std::io::Error::last_os_error();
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
