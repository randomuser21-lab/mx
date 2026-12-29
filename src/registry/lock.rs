use crate::util::lock_file;
use crate::util::{display_safe, ensure_dir, project_state_dir};
use std::cell::RefCell;
use std::collections::HashMap;
use std::fs;
use std::marker::PhantomData;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread::ThreadId;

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
pub(crate) fn workers_dir_calls() -> u64 {
    WORKERS_DIR_CALLS.with(std::cell::Cell::get)
}

#[cfg(test)]
pub(crate) fn reset_workers_dir_calls() {
    WORKERS_DIR_CALLS.with(|c| c.set(0));
}

pub(crate) fn workers_dir(root: &Path) -> PathBuf {
    #[cfg(test)]
    WORKERS_DIR_CALLS.with(|c| c.set(c.get() + 1));
    project_state_dir(root).join("workers")
}

/// A temp file left by `atomic_write` is `<file>.tmp.<pid>.<rand>`: a crash
/// between `File::create` and `rename` orphans it. Older than this, it is safe
/// to sweep; a live write finishes in milliseconds, so an hour never races one.
const TMP_STALE_SECS: u64 = 3600;

/// Re-run the orphaned-temp sweep at most once per interval: `ensure_state`
/// is on every save and lock path, and a long-lived dashboard otherwise
/// accumulates temps from writers that crashed after its one startup sweep
/// (RG-06). The interval matches the staleness bar, so a sweep can only
/// ever find files at least one more interval older than a live write.
const TMP_SWEEP_INTERVAL_SECS: u64 = TMP_STALE_SECS;
static LAST_TMP_SWEEP: AtomicU64 = AtomicU64::new(0);

/// Test hook: forget the last sweep time so the next `ensure_state` sweeps
/// regardless of when the previous one ran in this process.
#[cfg(test)]
pub(crate) fn reset_temp_sweep_for_test() {
    LAST_TMP_SWEEP.store(0, Ordering::Relaxed);
}

pub(crate) fn ensure_state(root: &Path) -> Result<(), String> {
    let dir = workers_dir(root);
    ensure_dir(&dir).map_err(|e| format!("cannot create state directory: {e}"))?;
    if let Some(state) = dir.parent() {
        crate::util::remember_project_root(state, root);
    }
    // Hygiene: reap temp files a crashed writer left behind (RG-06),
    // periodically rather than only once per process, so a long-lived
    // dashboard does not accumulate them until restart. A racing second
    // sweeper is harmless: removals are idempotent.
    let now = crate::util::now_secs();
    if now >= LAST_TMP_SWEEP.load(Ordering::Relaxed) + TMP_SWEEP_INTERVAL_SECS {
        LAST_TMP_SWEEP.store(now, Ordering::Relaxed);
        sweep_temp_files(&dir);
    }
    Ok(())
}

/// Remove `<file>.tmp.<pid>.<rand>` files older than [`TMP_STALE_SECS`]. The
/// `.tmp.` infix plus a numeric pid and a non-`json` extension distinguishes
/// a temp file from a record whose name merely contains `.tmp.`.
pub(super) fn sweep_temp_files(dir: &Path) {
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
        if tail
            .split_once('.')
            .is_none_or(|(pid, _)| pid.parse::<u32>().is_err())
        {
            continue;
        }
        let stale = fs::metadata(&path)
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age.as_secs() > TMP_STALE_SECS);
        if stale {
            let _ = fs::remove_file(&path);
        }
    }
}

/// One lock this thread holds: the descriptor that keeps the `flock` alive and
/// how many guards share it.
///
/// The descriptor lives in this table rather than in the guard because guards
/// can be dropped out of order. While it lived in the outermost guard, dropping
/// that guard first closed the descriptor and released the `flock` while this
/// table still reported depth > 0 — `lock()` then took the reentrant path and
/// handed the rest of the scope a guard with no lock behind it, which is exactly
/// the mutual exclusion the file is for.
struct HeldLock {
    /// Kept for its `Drop`: closing the descriptor is what releases the flock.
    _file: fs::File,
    depth: usize,
}

/// Advisory project lock around read-modify-write sequences. Reads stay
/// lock-free because writes are atomic renames.
pub(crate) struct RegistryLock {
    /// Which entry in `LOCK_DEPTH` this guard owns, so drop releases exactly
    /// that one.
    key: Option<PathBuf>,
    /// RG-06: the thread that acquired the lock. The depth table is
    /// thread-local, so a guard dropped on another thread would decrement
    /// the wrong thread's count — leaking its depth and silently
    /// disabling the flock for the owner. The guard is therefore `!Send`
    /// (see `_not_send`): safe code cannot move it across threads at all,
    /// and this id is the belt to that compile-time brace in `Drop`.
    owner: ThreadId,
    /// Makes `RegistryLock` `!Send`/`!Sync`: a `*mut ()` is neither.
    _not_send: PhantomData<*mut ()>,
}

// The same lock is taken by `save`, by `worker::spawn`, and by callers that
// read-check-write a record. A second `flock` on another descriptor would
// either block or silently weaken the first lock, so nested acquisitions on
// the same thread are counted here instead. The file lock still serialises
// other threads and other processes.
thread_local! {
    static LOCK_DEPTH: RefCell<HashMap<PathBuf, HeldLock>> = RefCell::new(HashMap::new());
}

pub(crate) fn lock(root: &Path) -> Result<RegistryLock, String> {
    let path = project_state_dir(root).join("workers.lock");
    // Fast reentrant path: a nested lock on the same thread already has the
    // state ensured and the descriptor open. Check the held table before
    // ensure_state's marker read/sweep and before opening the file again.
    let fast_key = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
    let held_fast = LOCK_DEPTH.with(|depth| {
        let mut depth = depth.borrow_mut();
        match depth.get_mut(&fast_key) {
            Some(held) => {
                held.depth += 1;
                true
            }
            None => false,
        }
    });
    if held_fast {
        return Ok(RegistryLock {
            key: Some(fast_key),
            owner: std::thread::current().id(),
            _not_send: PhantomData,
        });
    }
    ensure_state(root)?;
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
    // Reentrant: this thread already holds the flock, so take a second reference
    // to the same table entry instead of a second descriptor.
    let held = LOCK_DEPTH.with(|depth| {
        let mut depth = depth.borrow_mut();
        match depth.get_mut(&key) {
            Some(held) => {
                held.depth += 1;
                true
            }
            None => false,
        }
    });
    if !held {
        lock_file(&file).map_err(|e| {
            format!(
                "cannot lock {}: {}",
                display_safe(&path.display().to_string(), false),
                display_safe(&e.to_string(), false)
            )
        })?;
        LOCK_DEPTH.with(|depth| {
            depth.borrow_mut().insert(
                key.clone(),
                HeldLock {
                    _file: file,
                    depth: 1,
                },
            );
        });
    }
    Ok(RegistryLock {
        key: Some(key),
        owner: std::thread::current().id(),
        _not_send: PhantomData,
    })
}

impl Drop for RegistryLock {
    fn drop(&mut self) {
        debug_assert_eq!(self.owner, std::thread::current().id());
        // Decrement the depth even for reentrant guards. Only the guard that
        // takes the count to zero drops the descriptor and so releases the file
        // lock, which is what makes a drop order other than the acquisition
        // order safe: an inner guard outliving the outer one keeps the flock
        // held until the last of them goes.
        if let Some(key) = self.key.take() {
            LOCK_DEPTH.with(|depth| {
                let mut depth = depth.borrow_mut();
                match depth.get_mut(&key) {
                    Some(held) if held.depth > 1 => held.depth -= 1,
                    _ => {
                        depth.remove(&key);
                    }
                }
            });
        }
    }
}
