use super::status::claim_is_abandoned;
use super::*;
use crate::util::project_state_dir;
use std::fs;
use std::path::Path;

fn record(name: &str) -> Worker {
    Worker {
        incarnation: "".into(),
        name: name.into(),
        harness: "claude".into(),
        task: String::new().into(),
        dir: Path::new("/tmp").into(),
        session: format!("mx-{name}").into(),
        created: 1,
        updated: 1,
        status: "running".into(),
        orchestrator: String::new().into(),
        parent: String::new().into(),
        depth: 0,
        socket: String::new().into(),
        model: String::new().into(),
        launch: crate::registry::Launch::default(),
        objective: String::new().into(),
        health: crate::registry::Health::Unknown,
        last_output_secs: None,
        turn_failures: 0,
        turn_retry_at: None,
        idle: false,
    }
}

#[test]
fn a_symlinked_channel_is_replaced_and_never_written_through() {
    let root = crate::util::TempRoot::new("status-symlink");
    let dir = project_state_dir(&root).join("status");
    fs::create_dir_all(&dir).unwrap();
    let target = root.join("target");
    fs::write(&target, "keep me").unwrap();
    let channel = status_channel(&root, "alpha");
    std::os::unix::fs::symlink(&target, &channel).unwrap();
    assert_eq!(fs::read_to_string(&target).unwrap(), "keep me");
    write_status_channel(&root, "alpha", "done").unwrap();
    assert_eq!(
        fs::read_to_string(&channel).unwrap().lines().next(),
        Some("done")
    );
    assert_eq!(fs::read_to_string(&target).unwrap(), "keep me");
}

#[test]
fn a_symlinked_channel_is_not_merged() {
    let root = crate::util::TempRoot::new("status-merge");
    let dir = project_state_dir(&root).join("status");
    fs::create_dir_all(&dir).unwrap();
    let host = root.join("host");
    fs::write(&host, "done\n1\n").unwrap();
    let channel = status_channel(&root, "alpha");
    std::os::unix::fs::symlink(&host, &channel).unwrap();
    let mut workers = vec![record("alpha")];
    assert_eq!(merge_status_channels_into(&root, &mut workers, true), 0);
    assert_eq!(&*workers[0].status, "running");
    assert!(!channel.exists());
}

#[test]
fn a_renamed_record_still_receives_its_status() {
    let root = crate::util::TempRoot::new("status-renamed");
    let dir = workers_dir(&root);
    fs::create_dir_all(&dir).unwrap();
    // A record whose file name is not the canonical `file_stem(name)`: a legacy
    // or copied file. The merge must find it by content, not by the canonical
    // path (which does not exist), or the status is silently never applied.
    let w = record("alpha");
    let legacy = dir.join("old-copy.json");
    fs::write(&legacy, to_json(&w)).unwrap();
    write_status_channel(&root, "alpha", "done").unwrap();

    let mut workers = vec![record("alpha")];
    assert_eq!(merge_status_channels_into(&root, &mut workers, true), 1);
    assert_eq!(&*workers[0].status, "done");
    // Persisted to the real file, not a canonical one that never existed.
    assert_eq!(&*read_worker(&legacy).unwrap().status, "done");
    assert!(!status_channel(&root, "alpha").exists());
}

/// RG-03 deterministic interleave of the old read -> unlink race: a
/// report is claimed (renamed to staging), then a *newer* report is
/// written to the channel path, then the merge runs. The newer channel
/// report is applied — with the old read-then-unlink protocol it would have
/// been deleted unread by the first pass — and the claim stays with the live
/// merge that just took it, however old the report inside is.
#[test]
fn a_report_written_after_the_claim_rename_survives_the_merge() {
    let root = crate::util::TempRoot::new("status-claim-race");
    let dir = workers_dir(&root);
    fs::create_dir_all(&dir).unwrap();
    let w = record("alpha");
    fs::write(
        dir.join(format!("{}.json", file_stem(&w.name))),
        to_json(&w),
    )
    .unwrap();
    let channel = status_channel(&root, "alpha");
    fs::create_dir_all(channel.parent().unwrap()).unwrap();
    // Report A (waiting @100) is written, then claimed by rename exactly
    // as the merge claims it. The report is old, the claim is not.
    fs::write(&channel, "waiting\n100\n").unwrap();
    let staging = channel.with_file_name(format!(
        ".{}.claiming-{}-0-test",
        channel.file_name().unwrap().to_string_lossy(),
        std::process::id()
    ));
    fs::rename(&channel, &staging).unwrap();
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(120);
    fs::OpenOptions::new()
        .write(true)
        .open(&staging)
        .unwrap()
        .set_times(std::fs::FileTimes::new().set_modified(old))
        .unwrap();
    // Report B (done @200) lands on the channel path after the claim.
    fs::write(&channel, "done\n200\n").unwrap();

    let mut workers = vec![record("alpha")];
    let applied = merge_status_channels_into(&root, &mut workers, true);
    assert_eq!(applied, 1);
    assert_eq!(&*workers[0].status, "done");
    assert_eq!(workers[0].updated, 200);
    assert!(!channel.exists(), "the newer report is consumed");
    assert!(staging.exists(), "a live merge's claim must not be taken");
}

#[test]
fn a_claim_is_abandoned_a_minute_after_it_was_taken() {
    assert!(!claim_is_abandoned(1000, 1060));
    assert!(claim_is_abandoned(1000, 1061));
    assert!(!claim_is_abandoned(1000, 900));
}

/// RG-03 under a real concurrent writer: reports published by atomic
/// rename while merges run must neither tear nor vanish — the last
/// report ever written is the last one applied, and the channel ends
/// consumed. Alternating running/waiting keeps every transition legal.
#[test]
fn a_concurrent_channel_writer_loses_no_report() {
    let root = crate::util::TempRoot::new("status-concurrent");
    let dir = workers_dir(&root);
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join(format!("{}.json", file_stem("alpha"))),
        to_json(&record("alpha")),
    )
    .unwrap();
    let channel = status_channel(root.path(), "alpha");
    fs::create_dir_all(channel.parent().unwrap()).unwrap();
    let writer_channel = channel.clone();
    let writer = std::thread::spawn(move || {
        for i in 0..40u64 {
            let status = if i % 2 == 0 { "waiting" } else { "running" };
            crate::util::atomic_write_durable(
                &writer_channel,
                &format!("{status}\n{}\n", 1000 + i),
                false,
            )
            .unwrap();
        }
    });
    let mut workers = vec![record("alpha")];
    while !writer.is_finished() {
        merge_status_channels_into(&root, &mut workers, true);
    }
    writer.join().unwrap();
    for _ in 0..100 {
        if !channel.exists() {
            break;
        }
        merge_status_channels_into(&root, &mut workers, true);
    }
    assert!(!channel.exists(), "the final report was consumed, not lost");
    let live = read_worker(&dir.join(format!("{}.json", file_stem("alpha")))).unwrap();
    assert_eq!(
        live.updated, 1039,
        "the last report written is the last applied"
    );
    assert_eq!(&*live.status, "running");
}

/// RG-03: a malformed report (empty, or past the size cap) is consumed
/// and logged once by the merge — it must not stay on disk being retried
/// on every pass, and it must not touch the record.
#[test]
fn malformed_reports_are_consumed_not_retried() {
    let root = crate::util::TempRoot::new("status-malformed");
    let dir = workers_dir(&root);
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join(format!("{}.json", file_stem("alpha"))),
        to_json(&record("alpha")),
    )
    .unwrap();
    let channel = status_channel(&root, "alpha");
    fs::create_dir_all(channel.parent().unwrap()).unwrap();
    for contents in [String::new(), "x".repeat(5000)] {
        fs::write(&channel, &contents).unwrap();
        let mut workers = vec![record("alpha")];
        assert_eq!(merge_status_channels_into(&root, &mut workers, true), 0);
        assert_eq!(&*workers[0].status, "running");
        assert!(!channel.exists(), "malformed report consumed, not retried");
    }
}
