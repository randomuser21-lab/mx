//! Reclaiming `.draining-<pid>-<idx>` claims a crashed drain left behind.
//!
//! A drain claims a queue with a rename before reading it, so a crash mid-drain
//! leaves the claimed file with no live owner and its lines undelivered. Under
//! the project lock no other drainer is live, so a claim whose owner is gone (or
//! too old to trust a recycled pid) is folded back into the queue path.

use std::fs;
use std::path::Path;

/// Bytes one queue may hold before a drain refuses to touch it.
pub(crate) const MAILDROP_MAX: u64 = 64 << 20;

/// True when a process with this id is running. Linux exposes `/proc/<pid>`;
/// a missing entry means the owner is gone.
fn pid_alive(pid: u32) -> bool {
    Path::new(&format!("/proc/{}", pid)).exists()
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
        .map(|d| d.as_secs() as i64)
        .unwrap_or(meta.ctime());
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
            // No live queue: the claim becomes the queue, as before.
            let _ = fs::rename(&claimed, &target);
        } else {
            // A queue appeared after the crash. A rename would overwrite the
            // messages queued since, so fold the stale claim's lines in
            // instead; on failure the claim stays on disk for a later pass.
            merge_claim(&claimed, &target);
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
    if dst.metadata().map(|m| m.len() > 0).unwrap_or(false)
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
    }
}
