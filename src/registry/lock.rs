use crate::util::{display_safe, ensure_dir, project_state_dir};
use std::cell::RefCell;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

#[cfg(test)]
thread_local! {
    /// How many times `workers_dir` has been called on this thread. A perf test
    /// resets it, runs one `feed::Counter::scan`, and asserts the pass resolved
    /// the workers directory once for the whole batch rather than once per
    /// worker — the per-worker form canonicalizes the project root (a syscall)
    /// and hashes it into fresh strings N times for one directory.
    static WORKERS_DIR_CALLS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub fn workers_dir_calls() -> u64 {
    WORKERS_DIR_CALLS.with(|c| c.get())
}

#[cfg(test)]
pub fn reset_workers_dir_calls() {
    WORKERS_DIR_CALLS.with(|c| c.set(0));
}

pub fn workers_dir(root: &Path) -> PathBuf {
    #[cfg(test)]
    WORKERS_DIR_CALLS.with(|c| c.set(c.get() + 1));
    project_state_dir(root).join("workers")
}

/// Directory created by mx <= 0.1. Kept readable so existing workers survive
/// the rename.
pub(crate) fn legacy_agents_dir(root: &Path) -> PathBuf {
    project_state_dir(root).join("agents")
}

/// A temp file left by `atomic_write` is `<stem>.tmp.<pid>.<rand>`: a crash
/// between `File::create` and `rename` orphans it. Older than this, it is safe
/// to sweep; a live write finishes in milliseconds, so an hour never races one.
const TMP_STALE_SECS: u64 = 3600;

/// Run the orphaned-temp sweep at most once per process: `ensure_state` is on
/// every save and lock path, and the dashboard is long-lived.
static TMP_SWEPT: AtomicBool = AtomicBool::new(false);

pub fn ensure_state(root: &Path) -> Result<(), String> {
    let dir = workers_dir(root);
    ensure_dir(&dir).map_err(|e| format!("cannot create state directory: {}", e))?;
    // Startup hygiene: reap temp files a crashed writer left behind. The swap
    // keeps all but the first caller on a thread from rescanning the directory.
    if !TMP_SWEPT.swap(true, Ordering::Relaxed) {
        sweep_temp_files(&dir);
    }
    Ok(())
}

/// Remove `<stem>.tmp.<pid>.<rand>` files older than [`TMP_STALE_SECS`]. The
/// `.tmp.` infix plus a numeric pid and a non-`json` extension distinguishes
/// a temp file from a record whose name merely contains `.tmp.`.
fn sweep_temp_files(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|x| x.to_str()) == Some("json") {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Some((_, tail)) = name.split_once(".tmp.") else {
            continue;
        };
        // tail is `<pid>.<rand>`; the leading segment must be a real pid.
        if !tail
            .split_once('.')
            .map(|(pid, _)| pid.parse::<u32>().is_ok())
            .unwrap_or(false)
        {
            continue;
        }
        let stale = fs::metadata(&path)
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.elapsed().ok())
            .map(|age| age.as_secs() > TMP_STALE_SECS)
            .unwrap_or(false);
        if stale {
            let _ = fs::remove_file(&path);
        }
    }
}

/// Advisory project lock around read-modify-write sequences. Reads stay
/// lock-free because writes are atomic renames.
pub struct RegistryLock {
    /// `None` for a nested acquisition: the outermost guard owns the file.
    _file: Option<fs::File>,
    /// Which depth entry this guard owns, so drop releases exactly that one.
    key: Option<PathBuf>,
}

// The same lock is taken by `save`, by `worker::spawn`, and by callers that
// read-check-write a record. A second `flock` on another descriptor would
// either block or silently weaken the first lock, so nested acquisitions on
// the same thread are counted here instead. The file lock still serialises
// other threads and other processes.
thread_local! {
    static LOCK_DEPTH: RefCell<HashMap<PathBuf, usize>> = RefCell::new(HashMap::new());
}

pub fn lock(root: &Path) -> Result<RegistryLock, String> {
    ensure_state(root)?;
    let path = project_state_dir(root).join("workers.lock");
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .map_err(|e| {
            format!(
                "cannot open {}: {}",
                display_safe(&path.display().to_string(), false),
                display_safe(&e.to_string(), false)
            )
        })?;
    // Canonicalise so `/tmp/x` and `/tmp/x/` (or a relative spelling) share
    // one depth entry; otherwise a nested call would wait on our own lock.
    let key = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
    let nested = LOCK_DEPTH.with(|depth| depth.borrow().get(&key).copied().unwrap_or(0));
    if nested > 0 {
        LOCK_DEPTH.with(|depth| {
            if let Some(count) = depth.borrow_mut().get_mut(&key) {
                *count += 1;
            }
        });
        return Ok(RegistryLock {
            _file: None,
            key: Some(key),
        });
    }
    lock_file(&file).map_err(|e| {
        format!(
            "cannot lock {}: {}",
            display_safe(&path.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })?;
    LOCK_DEPTH.with(|depth| {
        depth.borrow_mut().insert(key.clone(), 1);
    });
    Ok(RegistryLock {
        _file: Some(file),
        key: Some(key),
    })
}

impl Drop for RegistryLock {
    fn drop(&mut self) {
        // Decrement the depth even for reentrant guards. Only the guard that
        // takes the count to zero releases the file lock, so dropping an inner
        // guard cannot unlock the registry while the outer scope still works.
        if let Some(key) = self.key.take() {
            LOCK_DEPTH.with(|depth| {
                let mut depth = depth.borrow_mut();
                match depth.get_mut(&key) {
                    Some(count) if *count > 1 => *count -= 1,
                    _ => {
                        depth.remove(&key);
                    }
                }
            });
        }
    }
}

/// How long [`lock`] waits for the project lock before failing. A plain
/// `flock` waits forever, so one wedged holder would hang every save, spawn
/// and status merge in the project with nothing to kill but the process. The
/// lock covers one read-modify-write of one record (a spawn's listing
/// included), so ten seconds is far past any healthy holder, and a timeout is
/// a failure the caller can report.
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
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

#[cfg(not(unix))]
pub(crate) fn lock_file(_file: &fs::File) -> std::io::Result<()> {
    Ok(())
}
