//! Reclaiming `.draining-<pid>-<idx>` claims a crashed drain left behind.
//!
//! A drain claims a queue with a rename before reading it, so a crash mid-drain
//! leaves the claimed file with no live owner and its lines undelivered. Under
//! the project lock no other drainer is live, so a claim whose owner is gone (or
//! too old to trust a recycled pid) is folded back into the queue path.

use crate::util::display_safe;
use std::cell::RefCell;
#[cfg(test)]
use std::cell::Cell;
use std::collections::HashSet;
use std::fs;
use std::path::Path;

/// Bytes one queue may hold before a drain refuses to touch it.
pub(crate) const MAILDROP_MAX: u64 = 64 << 20;

// MSG-01: warn once per (path, cause) about a message loss or a stranded
// batch. A persistent cause (a read-only directory refusing every
// rename-back, a claim that will not fold into its queue) recurs on
// every drain pass; the per-path set keeps it to one warning per cause
// per thread instead of one per pass, while a *new* cause on the same
// path still warns. The set clears wholesale past the cap, so a repeat
// warning can reappear rarely rather than the set growing for the life
// of a long-lived dashboard.
thread_local! {
    static LOSS_WARNED: RefCell<HashSet<(std::path::PathBuf, &'static str)>> =
        RefCell::new(HashSet::new());
    #[cfg(test)]
    static LOSS_WARNINGS: Cell<u64> = const { Cell::new(0) };
}

/// Emit `message` the first time this thread sees `(path, cause)`.
pub(crate) fn warn_once_loss(path: &Path, cause: &'static str, message: &str) {
    const WARNED_MAX: usize = 256;
    let first = LOSS_WARNED.with(|seen| {
        let mut seen = seen.borrow_mut();
        if seen.len() >= WARNED_MAX {
            seen.clear();
        }
        seen.insert((path.to_path_buf(), cause))
    });
    if first {
        #[cfg(test)]
        LOSS_WARNINGS.with(|count| count.set(count.get() + 1));
        crate::log::warning("messages", message);
    }
}

/// How many loss warnings this thread has emitted (test counter).
#[cfg(test)]
pub(crate) fn loss_warning_count() -> u64 {
    LOSS_WARNINGS.with(Cell::get)
}

/// Reset this thread's loss-warning counter and seen set, so a test
/// measures only its own drains. No production caller.
#[cfg(test)]
pub(crate) fn reset_loss_warnings() {
    LOSS_WARNINGS.with(|count| count.set(0));
    LOSS_WARNED.with(|seen| seen.borrow_mut().clear());
}

/// True when a process with this id is running. Linux exposes `/proc/<pid>`;
/// a missing entry means the owner is gone.
fn pid_alive(pid: u32) -> bool {
    Path::new(&format!("/proc/{pid}")).exists()
}

/// A claim at least this old is treated as abandoned even when its pid is
/// still alive. A crashed owner's pid can be recycled by an unrelated process,
/// which would otherwise strand the claim forever; the age check reclaims it.
/// A live claim never reaches this age: its ctime is the rename that created
/// it, and a drain is bounded and finishes in well under a second.
const STALE_CLAIM_AGE_SECS: u64 = 60;

/// Whether a `.draining-<pid>-<idx>` claim is abandoned: its owner is gone, or
/// the claim is old enough that a recycled pid can no longer vouch for it.
pub(crate) fn claim_is_stale(pid: u32, age_secs: u64) -> bool {
    !pid_alive(pid) || age_secs > STALE_CLAIM_AGE_SECS
}

/// Seconds since the claim's inode last changed. `rename` sets a file's ctime
/// to the moment it is claimed, so this is the claim's age even when the queue
/// it came from was last written long ago (which an mtime would misreport).
fn claim_age_secs(claimed: &Path) -> u64 {
    use std::os::unix::fs::MetadataExt;
    let Ok(meta) = fs::symlink_metadata(claimed) else {
        return 0;
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(meta.ctime(), |d| d.as_secs() as i64);
    (now - meta.ctime()).max(0) as u64
}

/// Reclaim `.{queue}.draining-{pid}-{idx}` files whose owning process is dead
/// back to their queue path, so a crash mid-drain does not strand messages.
/// The drain holds the project lock, so any claim still owned by a live pid is
/// not ours to touch and is left alone.
pub(crate) fn reclaim_stale_draining(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let claimed = entry.path();
        let Some(name) = claimed.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Some(rest) = name.strip_prefix('.') else {
            continue;
        };
        let Some((base, tail)) = rest.split_once(".draining-") else {
            continue;
        };
        if base.is_empty() {
            continue;
        }
        let Some((pid, _idx)) = tail.split_once('-') else {
            continue;
        };
        let Ok(pid) = pid.parse::<u32>() else {
            continue;
        };
        if !claim_is_stale(pid, claim_age_secs(&claimed)) {
            continue;
        }
        let target = dir.join(base);
        if fs::symlink_metadata(&target).is_err() {
            // No live queue: the claim becomes the queue, as before. A
            // failed rename strands the batch under its claim name
            // (MSG-01): say so once per claim, not silently every pass.
            if fs::rename(&claimed, &target).is_err() {
                warn_once_loss(
                    &claimed,
                    "reclaim-rename",
                    &format!(
                        "could not reclaim stale claim {}; its messages stay stranded in the claim file",
                        display_safe(&claimed.display().to_string(), false)
                    ),
                );
            }
        } else {
            // A queue appeared after the crash. A rename would overwrite the
            // messages queued since, so fold the stale claim's lines in
            // instead; on failure the claim stays on disk for a later pass
            // (MSG-01: warn once per claim instead of dropping the failure).
            if !merge_claim(&claimed, &target) {
                warn_once_loss(
                    &claimed,
                    "reclaim-merge",
                    &format!(
                        "could not fold stale claim {} into {}; its messages stay in the claim file",
                        display_safe(&claimed.display().to_string(), false),
                        display_safe(&target.display().to_string(), false)
                    ),
                );
            }
        }
    }
}

/// Append a stale claim's bytes to an existing live queue, then drop the
/// claim. A line boundary is kept: a queue whose last line is still partial
/// gets the newline its writer had not yet put down, so the first reclaimed
/// line is not glued onto it. False when the append failed, leaving the claim
/// in place.
fn merge_claim(claimed: &Path, target: &Path) -> bool {
    use std::io::{Read, Seek, Write};
    let Ok(mut src) = fs::File::open(claimed) else {
        return false;
    };
    let Ok(mut dst) = fs::OpenOptions::new()
        .create(true)
        .read(true)
        .append(true)
        .open(target)
    else {
        return false;
    };
    let mut needs_newline = false;
    if dst.metadata().is_ok_and(|m| m.len() > 0)
        && dst.seek(std::io::SeekFrom::End(-1)).is_ok()
    {
        let mut last = [0u8, 1];
        if dst.read(&mut last).is_ok() && last[0] != b'\n' {
            needs_newline = true;
        }
    }
    let ok = (!needs_newline || dst.write_all(b"\n").is_ok())
        && std::io::copy(&mut src, &mut dst).is_ok();
    if ok {
        let _ = fs::remove_file(claimed);
    }
    ok
}

/// Consume bytes from `file` until (and including) the next newline.
/// `None` when EOF arrives first.
pub(crate) fn skip_to_newline(file: &mut fs::File) -> Option<u64> {
    use std::io::Read;
    let mut probe = [0u8; 64 * 1024];
    let mut skipped = 0u64;
    loop {
        let n = file.read(&mut probe).ok()?;
        if n == 0 {
            return None;
        }
        if let Some(pos) = probe[..n].iter().position(|b| *b == b'\n') {
            return Some(skipped + pos as u64 + 1);
        }
        skipped += n as u64;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::messages::line;
    use crate::messages::test_support::{temp_root, worker_in};
    use crate::messages::{log_path, maildrop_path};

    #[test]
    fn a_claim_is_stale_when_its_pid_is_dead_or_too_old() {
        let alive = std::process::id();
        let dead = 999_999_999u32;
        // Dead owner: stale regardless of age.
        assert!(claim_is_stale(dead, 0));
        // Live owner, fresh claim: not stale (nominal behaviour unchanged).
        assert!(!claim_is_stale(alive, 0));
        // Live owner but the claim is old: a recycled pid must not strand it.
        assert!(claim_is_stale(alive, STALE_CLAIM_AGE_SECS + 1));
    }

    #[test]
    fn a_stale_claim_folds_into_a_queue_written_after_the_crash() {
        let root = temp_root("maildrop-stale-claim");
        let child = worker_in(&root, "child");
        let lead = worker_in(&root, "lead");
        let path = maildrop_path(&child);
        let dir = path.parent().unwrap();
        fs::create_dir_all(dir).unwrap();
        // A drain crashed and left its claimed batch behind (owner pid gone).
        let dead_pid = 999_999_999u32;
        let claimed = dir.join(format!(
            ".{}.draining-{}-0",
            path.file_name().unwrap().to_string_lossy(),
            dead_pid
        ));
        fs::write(
            &claimed,
            format!("{}\n", line("lead", "child", "from the crash")),
        )
        .unwrap();
        // A message queued *after* the crash: the live queue the old code
        // would have overwritten with the stale claim.
        fs::write(
            &path,
            format!("{}\n", line("lead", "child", "after the crash")),
        )
        .unwrap();

        // The reclaim folds the stale lines into the live queue, then the
        // pass delivers both: nothing is lost.
        assert_eq!(
            crate::messages::drain_maildrops(&root, &[child, lead], true),
            2
        );
        assert!(!path.exists(), "a fully delivered queue is removed");
        assert!(
            !claimed.exists(),
            "the stale claim is folded in and dropped"
        );
        let log = fs::read_to_string(log_path(&root, "lead")).unwrap();
        assert!(log.contains("\"after the crash\""), "{log}");
        assert!(log.contains("\"from the crash\""), "{log}");
        assert_eq!(log.lines().count(), 2, "no line lost or duplicated: {log}");
        // Chronological order: the crashed claim predates the line queued
        // after the crash, so it is delivered first.
        let claimed_at = log.find("\"from the crash\"").unwrap();
        let later_at = log.find("\"after the crash\"").unwrap();
        assert!(
            claimed_at < later_at,
            "the stale claim must precede post-crash appends: {log}"
        );
    }

    /// Hardening: folding a stale claim must refuse a symlinked queue
    /// (mirroring `inbox::append_line_path`'s `O_NOFOLLOW` refusal)
    /// instead of appending the claim's lines through the link into
    /// its target. The claim stays on disk for a later pass.
    #[test]
    fn a_stale_claim_refuses_to_fold_through_a_symlinked_queue() {
        let root = temp_root("maildrop-stale-claim-symlink");
        let child = worker_in(&root, "child");
        let path = maildrop_path(&child);
        let dir = path.parent().unwrap();
        fs::create_dir_all(dir).unwrap();
        let claimed = dir.join(format!(
            ".{}.draining-{}-0",
            path.file_name().unwrap().to_string_lossy(),
            999_999_999u32
        ));
        fs::write(
            &claimed,
            format!("{}\n", line("lead", "child", "from the crash")),
        )
        .unwrap();
        let victim = dir.join("victim.txt");
        fs::write(&victim, "secret\n").unwrap();
        std::os::unix::fs::symlink(&victim, &path).unwrap();

        reclaim_stale_draining(dir);

        assert!(
            claimed.exists(),
            "the claim is kept, not folded through the link"
        );
        assert_eq!(fs::read_to_string(&victim).unwrap(), "secret\n");
        assert!(
            fs::symlink_metadata(&path)
                .unwrap()
                .file_type()
                .is_symlink(),
            "the planted symlink is left exactly as found"
        );
    }

    /// MSG-01 warn-once counter: a claim whose rename-back fails on every
    /// pass (read-only directory) warns exactly once per (path, cause),
    /// instead of spamming every pass or staying silent forever.
    #[test]
    fn a_stranded_claim_warns_once_per_cause() {
        use std::os::unix::fs::PermissionsExt;
        let root = temp_root("maildrop-reclaim-warn");
        let child = worker_in(&root, "child");
        let path = maildrop_path(&child);
        let dir = path.parent().unwrap();
        fs::create_dir_all(dir).unwrap();
        let claimed = dir.join(format!(
            ".{}.draining-{}-0",
            path.file_name().unwrap().to_string_lossy(),
            999_999_999u32
        ));
        fs::write(&claimed, format!("{}\n", line("lead", "child", "stranded"))).unwrap();
        fs::set_permissions(dir, fs::Permissions::from_mode(0o555)).unwrap();
        reset_loss_warnings();
        reclaim_stale_draining(dir);
        reclaim_stale_draining(dir);
        fs::set_permissions(dir, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(claimed.exists(), "the claim is stranded, not dropped");
        assert!(!path.exists(), "the rename-back really did fail");
        assert_eq!(
            loss_warning_count(),
            1,
            "one warning per persistent cause, not one per pass"
        );
        // Once writable again the same claim reclaims normally.
        reclaim_stale_draining(dir);
        assert!(path.exists(), "the stranded claim folds back when it can");
    }
}
