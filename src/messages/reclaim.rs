//! Reclaiming the files a crashed drain left behind.
//!
//! A drain claims a queue with a rename before reading it, so a crash mid-drain
//! leaves the claimed file with no live owner and its lines undelivered. Under
//! the project lock no other drainer is live, so a claim whose owner is gone (or
//! too old to trust a recycled pid) is folded back into the queue path. The temp
//! files a drain writes beside it only ever hold copies, so they are deleted.

use crate::messages::paths::MAILDROP_FILE;
use crate::util::{display_safe, O_NOFOLLOW, O_NONBLOCK};
#[cfg(test)]
use std::cell::Cell;
use std::cell::RefCell;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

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

/// A file a drain leaves in the sandbox directory when it is killed.
enum Leftover {
    /// `.{queue}.draining-{pid}-{idx}`: the claimed queue, the only copy of its
    /// undelivered lines.
    Claim,
    /// `.{queue}.requeue-{pid}-{id}` or `.{queue}.publishing-{pid}-{seq}`:
    /// copies of lines whose claim or queue is only removed once they are
    /// published, so nothing is lost with it.
    Temp,
}

/// What `name` is to a drain, and the pid that created it.
fn parse_leftover(name: &str) -> Option<(Leftover, u32)> {
    let rest = name.strip_prefix('.')?;
    // An older mx named the requeue file after its claim:
    // `..{queue}.draining-{pid}-{idx}.requeue`.
    let (rest, nested) = match rest.strip_prefix('.') {
        Some(rest) => (rest, true),
        None => (rest, false),
    };
    let rest = rest.strip_prefix(MAILDROP_FILE)?.strip_prefix('.')?;
    let (verb, tail) = rest.split_once('-')?;
    let pid = tail.split_once('-')?.0.parse().ok()?;
    match (verb, nested) {
        ("draining", false) => Some((Leftover::Claim, pid)),
        ("draining", true) if tail.ends_with(".requeue") => Some((Leftover::Temp, pid)),
        ("requeue" | "publishing", false) => Some((Leftover::Temp, pid)),
        _ => None,
    }
}

/// Fold the claims in `dir` whose owning process is dead back into their queue,
/// so a crash mid-drain does not strand messages, and delete its temp files.
/// The drain holds the project lock, so a file still owned by a live pid is
/// not ours to touch and is left alone.
///
/// `false` when such a file was left: it goes stale by age alone, so the
/// directory must be walked again even if nothing in it changes.
pub(crate) fn reclaim_stale_draining(dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return true;
    };
    let mut settled = true;
    for entry in entries.flatten() {
        let claimed = entry.path();
        let Some(name) = claimed.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Some((leftover, pid)) = parse_leftover(name) else {
            continue;
        };
        if !claim_is_stale(pid, claim_age_secs(&claimed)) {
            settled = false;
            continue;
        }
        if matches!(leftover, Leftover::Temp) {
            let _ = fs::remove_file(&claimed);
            continue;
        }
        let target = dir.join(MAILDROP_FILE);
        // Publish the stale claim at the queue path. With no live queue
        // this reserves the path atomically; with one (messages queued
        // after the crash) the claim folds in *before* those lines -
        // it predates them - instead of a rename overwriting them. On
        // failure the claim stays on disk for a later pass (MSG-01:
        // warn once per claim instead of dropping the failure).
        let had_target = fs::symlink_metadata(&target).is_ok();
        if !publish_claim(&claimed, &target) {
            if had_target {
                warn_once_loss(
                    &claimed,
                    "reclaim-merge",
                    &format!(
                        "could not fold stale claim {} into {}; its messages stay in the claim file",
                        display_safe(&claimed.display().to_string(), false),
                        display_safe(&target.display().to_string(), false)
                    ),
                );
            } else {
                warn_once_loss(
                    &claimed,
                    "reclaim-rename",
                    &format!(
                        "could not reclaim stale claim {}; its messages stay stranded in the claim file",
                        display_safe(&claimed.display().to_string(), false)
                    ),
                );
            }
        }
    }
    settled
}

/// Outcome of one merge attempt against an existing live queue.
enum PublishMerge {
    /// The merged file replaced the queue; the caller consumes the source.
    Done,
    /// The queue or the source is not a regular file, or the merged file
    /// could not be written: leave the source untouched for a later pass.
    Refused,
    /// The queue changed while the merge snapshot was taken (an append
    /// landed outside the registry lock): retry against the new queue.
    Changed,
}

/// Sequence making merged-temp names unique within this process; the pid
/// in each name makes them unique across processes.
static PUBLISH_SEQ: AtomicU64 = AtomicU64::new(0);

/// Publish `src` as the queue at `dst`, consuming `src` on success and
/// leaving it untouched on failure.
///
/// `src` holds the older bytes (a drain claim, a requeue remainder, a
/// stale reclaim claim); `dst` is the live queue, which a sender may
/// have (re)created after `src` was taken. Publication never renames
/// `src` itself over `dst`:
///
/// - No live queue: `hard_link(src, dst)` reserves the path atomically
///   (it fails rather than overwriting if a queue appears first), and
///   the duplicate name `src` is then removed.
/// - A live queue exists: the two are merged in a fresh temp file as
///   `src` bytes first, then the live queue's bytes, so the older
///   claim precedes every append that landed after it, and the merged
///   file is renamed over the queue only once complete. A `src` whose
///   last line is still partial is terminated with a newline before
///   the live queue's first line (senders write each line in a single
///   `write_all`, so the fresh queue starts with a new line, never a
///   continuation of the claimed tail); a partial tail of the live
///   queue stays the tail of the merged file, untouched.
///
/// Callers hold the registry lock while publishing, and a sender
/// appends under the same lock (`send_as`), so the live queue cannot
/// change under a merge from any `mx` process. The merge still stamps
/// the queue (inode, length, mtime) before and after its snapshot and
/// retries when the stamp moved, narrowing the window for a writer
/// that ignores the lock; it never knowingly overwrites newer bytes.
///
/// `dst` is hardened exactly like `inbox::append_line_path`: it is
/// opened `O_NOFOLLOW|O_NONBLOCK` and the opened inode must be a
/// regular file, so a planted symlink, FIFO or device at the queue
/// path is refused - never followed, appended through, or replaced -
/// and the source is left in place for a later pass.
pub(crate) fn publish_claim(src: &Path, dst: &Path) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    let Ok(src_meta) = fs::symlink_metadata(src) else {
        return false;
    };
    for _ in 0..4 {
        // Crash window of a previous publication: the reservation link
        // landed but the source name was never removed, so `src` and
        // `dst` are two names for the one published inode (appends
        // since then went to that same inode, in order). Removing the
        // source name completes the publication without duplicating it.
        if src_meta.file_type().is_file()
            && fs::symlink_metadata(dst).is_ok_and(|dst_meta| {
                dst_meta.file_type().is_file()
                    && dst_meta.dev() == src_meta.dev()
                    && dst_meta.ino() == src_meta.ino()
            })
        {
            let _ = fs::remove_file(src);
            return true;
        }
        // Atomic reservation: `hard_link` fails rather than overwriting
        // when a queue already sits at `dst`, so this can never destroy
        // a queue created after `src` was taken.
        match fs::hard_link(src, dst) {
            Ok(()) => {
                let _ = fs::remove_file(src);
                return true;
            }
            Err(_) if fs::symlink_metadata(dst).is_err() => return false,
            Err(_) => {}
        }
        match merge_before_existing(src, dst) {
            PublishMerge::Done => {
                let _ = fs::remove_file(src);
                return true;
            }
            PublishMerge::Refused => return false,
            PublishMerge::Changed => {}
        }
    }
    false
}

/// Merge `src` before the live queue at `dst`: build
/// `src bytes [+ newline] + dst bytes` in a temp file beside `dst`,
/// sync it, verify the queue stamp did not move under the snapshot,
/// then rename it over `dst`. See [`publish_claim`] for the contract.
fn merge_before_existing(src: &Path, dst: &Path) -> PublishMerge {
    use std::io::{Read, Seek, Write};
    use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
    let Ok(mut dst_file) = fs::OpenOptions::new()
        .read(true)
        .custom_flags(O_NOFOLLOW | O_NONBLOCK)
        .open(dst)
    else {
        return if fs::symlink_metadata(dst).is_err() {
            PublishMerge::Changed
        } else {
            PublishMerge::Refused
        };
    };
    let Ok(dst_meta) = dst_file.metadata() else {
        return PublishMerge::Refused;
    };
    if !dst_meta.is_file() {
        return PublishMerge::Refused;
    }
    let dst_len = dst_meta.len();
    let dst_stamp = (
        dst_meta.dev(),
        dst_meta.ino(),
        dst_len,
        dst_meta.mtime_nsec(),
    );
    let Ok(mut src_file) = fs::OpenOptions::new()
        .read(true)
        .custom_flags(O_NOFOLLOW | O_NONBLOCK)
        .open(src)
    else {
        return PublishMerge::Refused;
    };
    let Ok(src_meta) = src_file.metadata() else {
        return PublishMerge::Refused;
    };
    if !src_meta.is_file() {
        return PublishMerge::Refused;
    }
    let src_len = src_meta.len();
    let mut src_last: Option<u8> = None;
    if src_len > 0 {
        let mut last = [0u8; 1];
        if src_file.seek(std::io::SeekFrom::End(-1)).is_err() || src_file.read(&mut last).is_err() {
            return PublishMerge::Refused;
        }
        src_last = Some(last[0]);
    }
    let dst_name = dst
        .file_name()
        .map_or_default(|n| n.to_string_lossy().into_owned());
    let mut tmp_path: Option<PathBuf> = None;
    let mut out: Option<fs::File> = None;
    for _ in 0..16 {
        let seq = PUBLISH_SEQ.fetch_add(1, Ordering::Relaxed);
        let candidate = dst.with_file_name(format!(
            ".{dst_name}.publishing-{}-{seq}",
            std::process::id()
        ));
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => {
                tmp_path = Some(candidate);
                out = Some(file);
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(_) => return PublishMerge::Refused,
        }
    }
    let (Some(tmp_path), Some(mut out)) = (tmp_path, out) else {
        return PublishMerge::Refused;
    };
    let mut ok = src_file.seek(std::io::SeekFrom::Start(0)).is_ok();
    if ok {
        ok = std::io::copy(&mut src_file, &mut out).is_ok();
    }
    if ok && src_len > 0 && dst_len > 0 && src_last != Some(b'\n') {
        ok = out.write_all(b"\n").is_ok();
    }
    if ok {
        ok = dst_file.seek(std::io::SeekFrom::Start(0)).is_ok()
            && std::io::copy(&mut dst_file, &mut out).is_ok();
    }
    if ok {
        ok = out.sync_all().is_ok();
    }
    drop(out);
    if !ok {
        let _ = fs::remove_file(&tmp_path);
        return PublishMerge::Refused;
    }
    let unchanged = fs::symlink_metadata(dst).is_ok_and(|meta| {
        meta.file_type().is_file()
            && (meta.dev(), meta.ino(), meta.len(), meta.mtime_nsec()) == dst_stamp
    });
    if !unchanged {
        let _ = fs::remove_file(&tmp_path);
        return PublishMerge::Changed;
    }
    if fs::rename(&tmp_path, dst).is_ok() {
        PublishMerge::Done
    } else {
        let _ = fs::remove_file(&tmp_path);
        PublishMerge::Refused
    }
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
        if crate::util::running_as_root("a claim that cannot be renamed back") {
            return;
        }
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

    /// The temp files of a killed drain hold copies: they are deleted, whatever
    /// mx version named them, and never published. The claim they came from is.
    #[test]
    fn temp_files_of_a_dead_drain_are_deleted_not_published() {
        let root = temp_root("maildrop-temp-leftovers");
        let path = maildrop_path(&worker_in(&root, "child"));
        let dir = path.parent().unwrap();
        fs::create_dir_all(dir).unwrap();
        let dead = 999_999_999u32;
        for name in [
            format!(".MESSAGES.jsonl.requeue-{dead}-0123abcd"),
            format!(".MESSAGES.jsonl.publishing-{dead}-0"),
            format!("..MESSAGES.jsonl.draining-{dead}-0.requeue"),
        ] {
            fs::write(dir.join(name), "copy\n").unwrap();
        }
        fs::write(
            dir.join(format!(".MESSAGES.jsonl.draining-{dead}-0")),
            "only copy\n",
        )
        .unwrap();
        // A live owner's file is left alone, and asks for another walk.
        let live = dir.join(format!(".MESSAGES.jsonl.requeue-{}-0", std::process::id()));
        fs::write(&live, "in use\n").unwrap();

        assert!(!reclaim_stale_draining(dir));

        assert!(live.exists());
        fs::remove_file(&live).unwrap();
        let left: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name())
            .collect();
        assert_eq!(left, ["MESSAGES.jsonl"]);
        assert_eq!(fs::read_to_string(&path).unwrap(), "only copy\n");
        assert!(reclaim_stale_draining(dir));
    }
}
