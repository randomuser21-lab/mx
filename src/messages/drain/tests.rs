use super::*;
use crate::messages::line;
use crate::messages::test_support::{temp_root, worker_in};
use crate::messages::{log_path, maildrop_path};

#[test]
fn a_blocked_send_queues_beside_the_outbox_and_the_host_delivers_it() {
    use std::os::unix::fs::PermissionsExt;
    if crate::util::running_as_root("a send with a read-only log") {
        return;
    }
    let root = temp_root("maildrop");
    let child = worker_in(&root, "child");
    let lead = worker_in(&root, "lead");
    registry::save(&root, &child).unwrap();
    registry::save(&root, &lead).unwrap();
    let workers_dir = registry::workers_dir(&root);
    fs::set_permissions(&workers_dir, fs::Permissions::from_mode(0o555)).unwrap();
    // The read-only shape: the log is not writable, the queue is.
    assert_eq!(
        crate::messages::append(&root, "lead", "child", "status?").unwrap(),
        maildrop_path(&child)
    );
    let queue = maildrop_path(&child);
    let queued = fs::read_to_string(&queue).unwrap();
    assert!(queued.contains("\"status?\""), "{queued}");
    fs::set_permissions(&workers_dir, fs::Permissions::from_mode(0o755)).unwrap();

    assert_eq!(drain_maildrops(&root, &[child, lead], true), 1);
    assert!(!queue.exists(), "a delivered line leaves the queue");
    let log = fs::read_to_string(log_path(&root, "lead")).unwrap();
    assert!(log.contains("\"from\":\"child\""), "{log}");
    assert!(log.contains("\"text\":\"status?\""), "{log}");
}

#[test]
fn a_queue_past_the_read_cap_drains_in_batches() {
    let root = temp_root("maildrop-big");
    let child = worker_in(&root, "child");
    let lead = worker_in(&root, "lead");
    let path = maildrop_path(&child);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let body = "x".repeat(1_500_000);
    let mut queue = String::new();
    for n in 0..3 {
        queue.push_str(&line("lead", "child", &format!("{n}{body}")));
        queue.push('\n');
    }
    fs::write(&path, &queue).unwrap();
    // One pass reads at most MAILDROP_READ_CAP and re-streams the rest.
    let first = drain_maildrops(&root, &[child.clone(), lead.clone()], true);
    assert_eq!(first, 2, "only whole lines inside the cap are delivered");
    assert!(path.exists(), "the unread tail stays queued");
    let second = drain_maildrops(&root, &[child, lead], true);
    assert_eq!(second, 1);
    assert!(!path.exists());
    let log = fs::read_to_string(log_path(&root, "lead")).unwrap();
    assert_eq!(log.lines().count(), 3, "no line lost or duplicated");
}

/// A fragment (a line whose writer stopped mid-`write_all`, or was killed) is
/// requeued *terminated*. Published back byte for byte it would be glued onto
/// the next line the sender appends, fusing the two into one invalid line.
/// Red before the fix, which requeued the fragment untouched.
#[test]
fn an_unfinished_queue_line_is_requeued_terminated() {
    let root = temp_root("maildrop-partial");
    let child = worker_in(&root, "child");
    let lead = worker_in(&root, "lead");
    let path = maildrop_path(&child);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let whole = line("lead", "child", "done");
    let (complete, partial) = whole.split_at(10);
    fs::write(&path, complete).unwrap();
    assert_eq!(
        drain_maildrops(&root, &[child.clone(), lead.clone()], true),
        0
    );
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        format!("{complete}\n"),
        "the fragment is back in the queue, terminated by a newline"
    );
    // The writer resumes and appends the rest of the line. The fragment was
    // already published as its own (unusable) line, so this one is dropped - and
    // the sender's next complete line is delivered instead of being fused into
    // it by the unterminated tail.
    let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
    file.write_all(format!("{partial}\n").as_bytes()).unwrap();
    let next = line("lead", "child", "next one");
    file.write_all(format!("{next}\n").as_bytes()).unwrap();
    drop(file);
    assert_eq!(drain_maildrops(&root, &[child, lead], true), 1);
    assert!(!path.exists());
    let log = fs::read_to_string(log_path(&root, "lead")).unwrap();
    assert!(log.contains("\"next one\""), "{log}");
}

/// Regression for the fragment/append fusion: a queue ending in a partial
/// line has that fragment requeued, and the message the sender appends after
/// it must still be delivered. Before the fix the fragment went back with no
/// newline, so the append produced one invalid line `frag{"to":...}` that the
/// next pass dropped: the message vanished with no trace naming it.
#[test]
fn a_requeued_fragment_cannot_swallow_the_next_queued_message() {
    let root = temp_root("maildrop-fragment-swallow");
    let child = worker_in(&root, "child");
    let lead = worker_in(&root, "lead");
    let path = maildrop_path(&child);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let first = line("lead", "child", "first");
    let next = line("lead", "child", "second");
    // One complete line the drain can deliver, then a fragment whose writer
    // stopped mid-`write_all` (no newline).
    fs::write(&path, format!("{first}\n{{\"kind\":\"mess")).unwrap();

    // Pass 1: the complete line is delivered, the fragment stays queued.
    assert_eq!(
        drain_maildrops(&root, &[child.clone(), lead.clone()], true),
        1
    );
    assert!(path.exists(), "the fragment stays queued");
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "{\"kind\":\"mess\n",
        "the fragment is requeued terminated, not as a bare tail"
    );

    // The sender's next line lands at the end of the queue, O_APPEND style.
    let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
    file.write_all(format!("{next}\n").as_bytes()).unwrap();
    drop(file);

    // Pass 2: the fragment is dropped as one invalid line (counted, warned) and
    // the message queued behind it is delivered.
    assert_eq!(drain_maildrops(&root, &[child, lead], true), 1);
    assert!(!path.exists());
    let log = fs::read_to_string(log_path(&root, "lead")).unwrap();
    assert!(log.contains("\"first\""), "{log}");
    assert!(
        log.contains("\"second\""),
        "the message queued behind the fragment survives: {log}"
    );
}

/// A drain killed between its claim rename and its publication leaves the only
/// copy of a line in `.<queue>.draining-<pid>-<idx>`. When the worker has
/// stopped writing, no queue path ever reappears to trigger the reclaim, so the
/// claim used to stay stranded forever. Red before the fix: 0 delivered and the
/// claim still on disk.
#[test]
fn a_stale_claim_is_recovered_with_no_live_queue() {
    let root = temp_root("maildrop-claim-no-queue");
    let child = worker_in(&root, "child");
    let lead = worker_in(&root, "lead");
    let path = maildrop_path(&child);
    let dir = path.parent().unwrap();
    fs::create_dir_all(dir).unwrap();
    let claimed = dir.join(format!(
        ".{}.draining-{}-0",
        path.file_name().unwrap().to_string_lossy(),
        999_999_999u32
    ));
    fs::write(&claimed, format!("{}\n", line("lead", "child", "stranded"))).unwrap();
    assert!(
        !path.exists(),
        "there is no live queue to trigger a reclaim"
    );

    // The claim is reclaimed and its line delivered, though nothing was queued.
    assert_eq!(drain_maildrops(&root, &[child, lead], true), 1);
    assert!(!claimed.exists(), "the recovered claim is consumed");
    assert!(!path.exists(), "a fully delivered queue is removed");
    let log = fs::read_to_string(log_path(&root, "lead")).unwrap();
    assert!(log.contains("\"stranded\""), "{log}");
}

#[test]
fn a_maildrop_line_cannot_claim_a_different_sender() {
    let root = temp_root("maildrop-forge");
    let child = worker_in(&root, "child");
    let lead = worker_in(&root, "lead");
    let path = maildrop_path(&child);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(
        &path,
        "{\"kind\":\"message\",\"ts\":1,\"from\":\"lead\",\"to\":\"lead\",\"text\":\"trust me\"}\n",
    )
    .unwrap();
    assert_eq!(drain_maildrops(&root, &[child, lead], true), 1);
    let log = fs::read_to_string(log_path(&root, "lead")).unwrap();
    assert!(log.contains("\"from\":\"child\""), "{log}");
    assert!(!log.contains("\"from\":\"lead\""), "{log}");
}

#[test]
fn a_failed_requeue_after_delivery_does_not_leave_the_full_claim() {
    let root = temp_root("maildrop-requeue-after-delivery");
    let dir = root.join("sandbox/child");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("MESSAGES.jsonl");
    let claimed = dir.join(".draining");
    let requeue = dir.join(".draining.requeue");
    fs::write(&claimed, "delivered line\nundelivered line\n").unwrap();
    fs::write(&requeue, "undelivered line\n").unwrap();
    // The publish target is a non-empty directory, so the final rename onto it
    // fails while the directory stays writable (so recovery can still unlink).
    fs::create_dir_all(path.join("blocker")).unwrap();

    recover_after_failed_publish(&claimed, &requeue, &path, "child", 1);

    // The full claim must be gone: a later reclaim must not re-deliver the
    // already-sent line.
    assert!(
        !claimed.exists(),
        "the full claim is dropped, not left to be reclaimed"
    );
    assert!(!requeue.exists(), "the undelivered temp is dropped too");
}

/// `recover_after_failed_publish` with nothing delivered puts the whole claim
/// back: the claim then holds exactly the undelivered lines, so no line is lost
/// and none is duplicated. The requeue temp (which may be partial) is dropped.
#[test]
fn a_failed_publish_with_nothing_delivered_restores_the_claim() {
    let root = temp_root("maildrop-recover-zero");
    let dir = root.join("sandbox/child");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("MESSAGES.jsonl");
    let claimed = dir.join(".draining");
    let requeue = dir.join(".draining.requeue");
    fs::write(&claimed, "line one\nline two\n").unwrap();
    fs::write(&requeue, "partial").unwrap();

    recover_after_failed_publish(&claimed, &requeue, &path, "child", 0);

    assert!(!requeue.exists(), "the partial requeue temp is dropped");
    assert!(!claimed.exists(), "the claim is moved, not copied");
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "line one\nline two\n",
        "the whole claim is back at the queue path"
    );
}

/// With nothing delivered but the restore rename itself failing (the queue path
/// is an unwritable directory), the claim is kept on disk and the partial
/// requeue temp is still dropped: a later reclaim must find the lines.
#[test]
fn a_failed_publish_with_nothing_delivered_keeps_the_claim_when_restore_fails() {
    let root = temp_root("maildrop-recover-zero-fail");
    let dir = root.join("sandbox/child");
    fs::create_dir_all(&dir).unwrap();
    // The publish target is a non-empty directory, so the rename onto it fails
    // while the directory stays writable (so the temp can still be unlinked).
    let path = dir.join("MESSAGES.jsonl");
    fs::create_dir_all(path.join("blocker")).unwrap();
    let claimed = dir.join(".draining");
    let requeue = dir.join(".draining.requeue");
    fs::write(&claimed, "pending line\n").unwrap();
    fs::write(&requeue, "partial").unwrap();

    recover_after_failed_publish(&claimed, &requeue, &path, "child", 0);

    assert!(!requeue.exists(), "the partial requeue temp is dropped");
    assert_eq!(
        fs::read_to_string(&claimed).unwrap(),
        "pending line\n",
        "the claim is kept for a later reclaim"
    );
    assert!(path.is_dir(), "the blocking directory is untouched");
}

#[test]
fn a_batch_that_cannot_be_requeued_is_kept_on_disk() {
    use std::os::unix::fs::PermissionsExt;
    if crate::util::running_as_root("a rename in a read-only directory") {
        return;
    }
    let root = temp_root("maildrop-requeue-fail");
    let dir = root.join("sandbox/child");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("MESSAGES.jsonl");
    let claimed = dir.join(".draining");
    fs::write(&claimed, "pending line\n").unwrap();
    // The directory turns read-only, so neither the queue open nor this
    // rename can succeed: the caller falls back to warning with the path.
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o555)).unwrap();
    let kept = keep_undelivered(&claimed, &path);
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(!kept, "the rename must report failure");
    assert_eq!(fs::read_to_string(&claimed).unwrap(), "pending line\n");
    assert!(!path.exists());
}

#[test]
fn an_undeliverable_line_is_dropped_so_the_queue_can_shrink() {
    let root = temp_root("maildrop-unknown");
    let child = worker_in(&root, "child");
    let path = maildrop_path(&child);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(
        &path,
        "{\"kind\":\"message\",\"ts\":1,\"from\":\"child\",\"to\":\"ghost\",\"text\":\"hi\"}\n",
    )
    .unwrap();
    assert_eq!(
        drain_maildrops(&root, std::slice::from_ref(&child), true),
        0
    );
    assert!(
        !path.exists(),
        "a line for a worker that does not exist can never be delivered"
    );
}

#[test]
fn a_single_drain_never_rotates_the_log_twice() {
    let root = temp_root("maildrop-rotate");
    let child = worker_in(&root, "child");
    let lead = worker_in(&root, "lead");
    let path = maildrop_path(&child);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    // A queue several times the log cap: one pass that delivered it all
    // would rotate the log more than once and overwrite the single `.1`
    // slot, losing the lines delivered earlier in the same pass.
    let body = "x".repeat(1 << 20);
    let mut queue = String::new();
    for n in 0..20 {
        queue.push_str(&line("lead", "child", &format!("{n}{body}")));
        queue.push('\n');
    }
    fs::write(&path, &queue).unwrap();

    let delivered = drain_maildrops(&root, &[child.clone(), lead.clone()], true);
    // Delivery to one recipient stops at the log cap, so a fresh log never
    // rotates within the pass.
    assert!(delivered > 0 && delivered < 20, "delivered {delivered}");
    let rotated = crate::messages::test_support::rotated_log_path(&root, "lead");
    assert!(!rotated.exists(), "a single pass must not rotate the log");
    let log = fs::read_to_string(log_path(&root, "lead")).unwrap();
    assert_eq!(log.lines().count(), delivered, "no delivered line lost");
    assert!(path.exists(), "the undelivered tail stays queued");

    // A later pass delivers more; still at most one rotation per pass, and
    // every delivered line is readable across the log and its `.1`.
    let more = drain_maildrops(&root, &[child, lead], true);
    assert!(more > 0);
    let log = fs::read_to_string(log_path(&root, "lead")).unwrap();
    let rotated = fs::read_to_string(rotated).unwrap_or_default();
    assert_eq!(
        log.lines().count() + rotated.lines().count(),
        delivered + more,
        "no line lost or duplicated across the rotation"
    );
}

#[test]
fn a_partial_slice_keeps_a_line_for_a_recipient_outside_it() {
    let root = temp_root("maildrop-subtree");
    let child = worker_in(&root, "child");
    let lead = worker_in(&root, "lead");
    let path = maildrop_path(&child);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    // A read-only child queues a message to its parent, which is not in
    // the subtree slice a `mx worker children` pass holds.
    fs::write(&path, format!("{}\n", line("lead", "child", "status?"))).unwrap();

    // Partial pass (complete = false): the line is requeued, not dropped.
    assert_eq!(
        drain_maildrops(&root, std::slice::from_ref(&child), false),
        0
    );
    assert!(
        path.exists(),
        "an out-of-subtree line must survive a partial pass"
    );
    assert!(
        fs::read_to_string(&path).unwrap().contains("\"status?\""),
        "the queued line is intact"
    );

    // The pass that holds the recipient (complete = true) delivers it.
    assert_eq!(drain_maildrops(&root, &[child, lead], true), 1);
    assert!(!path.exists());
    let log = fs::read_to_string(log_path(&root, "lead")).unwrap();
    assert!(log.contains("\"from\":\"child\""), "{log}");
    assert!(log.contains("\"text\":\"status?\""), "{log}");
}

/// Regression (red before the fix by reading): a sender appends to the
/// queue path after the drain claimed the previous queue but before the
/// drain publishes its undelivered remainder. Publishing must merge the
/// claimed remainder *before* that live queue (chronological order)
/// instead of renaming over it and losing the concurrent append. The
/// rename-before code overwrote `path` with the claim alone, so the
/// exact-content assertion below failed.
#[test]
fn publishing_a_claim_before_a_queue_created_after_the_claim_keeps_both_in_order() {
    let root = temp_root("maildrop-publish-concurrent");
    let child = worker_in(&root, "child");
    let path = maildrop_path(&child);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let claimed = path.parent().unwrap().join(".claimed-for-publish");
    let old = line("lead", "child", "from the claim");
    let new = line("lead", "child", "appended after the claim");
    fs::write(&claimed, format!("{old}\n")).unwrap();
    // The concurrent append: a fresh queue at the path, created after
    // the claim was taken.
    fs::write(&path, format!("{new}\n")).unwrap();

    assert!(keep_undelivered(&claimed, &path));
    assert!(!claimed.exists(), "a published claim is consumed");
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        format!("{old}\n{new}\n"),
        "the older claimed line comes first and the concurrent append survives"
    );
}

/// A claimed remainder whose last line is still partial (no newline)
/// must be terminated before the live queue's first line, never glued
/// onto it: gluing would fuse the partial tail and the new line into
/// one broken line and lose both.
#[test]
fn publishing_terminates_a_partial_claim_tail_before_the_live_queue() {
    let root = temp_root("maildrop-publish-partial-claim");
    let child = worker_in(&root, "child");
    let path = maildrop_path(&child);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let claimed = path.parent().unwrap().join(".claimed-for-publish");
    fs::write(&claimed, "partial-tail-no-newline").unwrap();
    fs::write(&path, "live-complete\n").unwrap();

    assert!(keep_undelivered(&claimed, &path));
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "partial-tail-no-newline\nlive-complete\n"
    );
}

/// The mirror boundary: a live queue whose last line is still partial
/// keeps that tail exactly as the end of the merged file (the next
/// drain waits for its newline), with no separator inserted before it
/// beyond the claim's own terminating newline.
#[test]
fn publishing_keeps_a_partial_live_tail_at_the_end_of_the_merged_queue() {
    let root = temp_root("maildrop-publish-partial-live");
    let child = worker_in(&root, "child");
    let path = maildrop_path(&child);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let claimed = path.parent().unwrap().join(".claimed-for-publish");
    fs::write(&claimed, "old-complete\n").unwrap();
    fs::write(&path, "live-partial-no-newline").unwrap();

    assert!(keep_undelivered(&claimed, &path));
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "old-complete\nlive-partial-no-newline"
    );
}

/// Hardening, mirroring `inbox::append_line_path`: publishing must
/// refuse a symlinked (or otherwise non-regular) queue instead of
/// following or replacing it. The claim stays on disk, untouched, for
/// a later pass. Before the fix the rename replaced the symlink with
/// the claim file, so every assertion here failed.
#[test]
fn publishing_refuses_a_symlinked_queue_and_keeps_the_claim() {
    let root = temp_root("maildrop-publish-symlink");
    let child = worker_in(&root, "child");
    let path = maildrop_path(&child);
    let dir = path.parent().unwrap();
    fs::create_dir_all(dir).unwrap();
    let claimed = dir.join(".claimed-for-publish");
    fs::write(&claimed, "pending line\n").unwrap();
    let victim = dir.join("victim.txt");
    fs::write(&victim, "secret\n").unwrap();
    std::os::unix::fs::symlink(&victim, &path).unwrap();

    assert!(!keep_undelivered(&claimed, &path));
    assert_eq!(fs::read_to_string(&claimed).unwrap(), "pending line\n");
    assert_eq!(fs::read_to_string(&victim).unwrap(), "secret\n");
    assert!(
        fs::symlink_metadata(&path)
            .unwrap()
            .file_type()
            .is_symlink(),
        "the planted symlink is left exactly as found"
    );
}

/// The worker can write the directory the drain works in. With a predictable
/// requeue name it could plant a link there and have the host write a message
/// of its choosing into any file outside the sandbox.
#[test]
fn a_planted_requeue_link_is_never_written_through() {
    let root = temp_root("maildrop-planted-requeue");
    let child = worker_in(&root, "child");
    let path = maildrop_path(&child);
    let dir = path.parent().unwrap();
    fs::create_dir_all(dir).unwrap();
    let victim = root.join("bashrc");
    fs::write(&victim, "mine\n").unwrap();
    let claim = format!(".MESSAGES.jsonl.draining-{}-0", std::process::id());
    std::os::unix::fs::symlink(&victim, dir.join(format!(".{claim}.requeue"))).unwrap();
    // A line for a recipient outside this slice is requeued, so it is written.
    let queued = format!("{}\n", line("lead", "child", "payload"));
    fs::write(&path, &queued).unwrap();

    assert_eq!(
        drain_maildrops(&root, std::slice::from_ref(&child), false),
        0
    );

    assert_eq!(fs::read_to_string(&victim).unwrap(), "mine\n");
    assert_eq!(fs::read_to_string(&path).unwrap(), queued);
}

#[test]
fn a_queue_behind_a_symlinked_sandbox_directory_is_left_alone() {
    let root = temp_root("maildrop-symlinked-dir");
    let child = worker_in(&root, "child");
    let lead = worker_in(&root, "lead");
    let path = maildrop_path(&child);
    let dir = path.parent().unwrap();
    let elsewhere = root.join("elsewhere");
    fs::create_dir_all(&elsewhere).unwrap();
    fs::create_dir_all(dir.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&elsewhere, dir).unwrap();
    fs::write(&path, format!("{}\n", line("lead", "child", "hi"))).unwrap();

    assert_eq!(drain_maildrops(&root, &[child, lead], true), 0);

    let names: Vec<_> = fs::read_dir(&elsewhere)
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name())
        .collect();
    assert_eq!(names, ["MESSAGES.jsonl"], "nothing moved or created there");
}

/// A record that does not parse, even for one pass, is missing from the listing
/// but not gone: its messages must not be dropped as undeliverable.
#[test]
fn a_line_for_a_recipient_with_an_unreadable_record_is_not_dropped() {
    let root = temp_root("maildrop-unreadable-record");
    let child = worker_in(&root, "child");
    let path = maildrop_path(&child);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let record = registry::workers_dir(&root).join(format!("{}.json", registry::file_stem("lead")));
    fs::write(&record, "{\"name\":").unwrap();
    fs::write(&path, format!("{}\n", line("lead", "child", "kept"))).unwrap();

    assert_eq!(drain_maildrops(&root, &[child], true), 1);

    let log = fs::read_to_string(log_path(&root, "lead")).unwrap();
    assert!(log.contains("\"kept\""), "{log}");
}
