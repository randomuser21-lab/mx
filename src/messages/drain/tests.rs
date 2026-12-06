use super::*;
use crate::messages::line;
use crate::messages::test_support::{temp_root, worker_in};
use crate::messages::{log_path, maildrop_path};

#[test]
fn a_blocked_send_queues_beside_the_outbox_and_the_host_delivers_it() {
    use std::os::unix::fs::PermissionsExt;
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

#[test]
fn an_unfinished_queue_line_waits_for_its_newline() {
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
    assert_eq!(fs::read_to_string(&path).unwrap(), complete);
    // The writer finishes the line: now it is a message.
    let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
    file.write_all(format!("{partial}\n").as_bytes()).unwrap();
    assert_eq!(drain_maildrops(&root, &[child, lead], true), 1);
    assert!(!path.exists());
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
