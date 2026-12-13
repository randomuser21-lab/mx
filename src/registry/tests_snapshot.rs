use super::tests::sample;
use super::*;
use crate::util::TempRoot;
use std::path::PathBuf;

/// Resident bytes the record memo holds, for the size test below.
fn memo_bytes() -> usize {
    RECORD_STAMPS.with(|memo| {
        let memo = memo.borrow();
        let mut total =
            (memo.entries.capacity() + memo.fresh.capacity()) * std::mem::size_of::<Remembered>();
        for entry in memo.entries.iter().chain(memo.fresh.iter()) {
            total += entry.file.len() + entry.name.len();
        }
        total
    })
}

/// The memo is retained for the life of the refresh thread, so its size is
/// a budget, not a detail: measured 192 kB for 2000 records, 96 bytes per
/// record, after the switch from a `HashMap<PathBuf, _>` (577 kB) to a
/// sorted `Vec` keyed by the directory and the file name. The ceiling is
/// well under the old figure so a regression that reintroduces path keys
/// or a bucket array fails here.
#[test]
fn the_record_memo_stays_within_its_budget() {
    let root = TempRoot::new("regmemo");
    ensure_state(&root).unwrap();
    for i in 0..2000 {
        save(&root, &sample(&format!("w{i:04}"), 1)).unwrap();
    }
    let cold = list_snapshot(&root, None).unwrap();
    assert_eq!(cold.workers.len(), 2000);
    let cold_bytes = memo_bytes();
    // A steady-state pass must not grow the memo.
    let warm = list_snapshot(&root, Some(cold)).unwrap();
    assert_eq!(warm.workers.len(), 2000);
    let warm_bytes = memo_bytes();
    eprintln!(
        "record memo: {} bytes for 2000 records ({} B/record)",
        warm_bytes,
        warm_bytes / 2000
    );
    assert_eq!(cold_bytes, warm_bytes, "a steady pass changed the memo");
    // The old shape (a HashMap keyed by PathBuf) measured 577 kB here.
    assert!(warm_bytes < 210_000, "memo grew to {warm_bytes} bytes");
}

#[test]
fn reused_records_match_a_cold_list() {
    let root = TempRoot::new("regreuse");
    ensure_state(&root).unwrap();
    for (i, name) in ["alpha", "beta", "gamma"].iter().enumerate() {
        let mut worker = sample(name, i as u64 + 1);
        worker.parent = if i == 2 { "alpha".into() } else { "".into() };
        save(&root, &worker).unwrap();
    }
    let cold = list_snapshot(&root, None).unwrap();
    // A second pass with the same list handed back must move the records,
    // not re-derive them: the outcome still has to be identical.
    let warm = list_snapshot(&root, Some(cold.clone())).unwrap();
    let key = |list: &[Worker]| {
        list.iter()
            .map(|w| (w.name.clone(), w.task.clone(), w.updated, w.parent.clone()))
            .collect::<Vec<_>>()
    };
    assert_eq!(key(&cold.workers), key(&warm.workers));
    // And a third pass in the other direction (cold list again) still
    // agrees, which catches a memo that latched onto a stale name.
    let warm_again = list_snapshot(&root, Some(warm)).unwrap();
    assert_eq!(key(&cold.workers), key(&warm_again.workers));
}

#[test]
fn a_changed_record_is_reread_when_reusing() {
    let root = TempRoot::new("regtouch");
    ensure_state(&root).unwrap();
    save(&root, &sample("alpha", 1)).unwrap();
    save(&root, &sample("beta", 1)).unwrap();
    let before = list_snapshot(&root, None).unwrap();
    let mut touched = sample("alpha", 2);
    touched.task = "rewritten".into();
    save(&root, &touched).unwrap();
    let after = list_snapshot(&root, Some(before)).unwrap();
    let alpha = after
        .workers
        .iter()
        .find(|w| w.name == "alpha".into())
        .unwrap();
    assert_eq!(alpha.task, "rewritten".into());
    assert_eq!(alpha.updated, 2);
}

#[test]
fn a_deleted_record_leaves_the_list_and_the_memo() {
    let root = TempRoot::new("regdel");
    ensure_state(&root).unwrap();
    save(&root, &sample("alpha", 1)).unwrap();
    save(&root, &sample("beta", 1)).unwrap();
    let before = list_snapshot(&root, None).unwrap();
    remove(&root, "beta").unwrap();
    let after = list_snapshot(&root, Some(before)).unwrap();
    assert_eq!(after.workers.len(), 1);
    assert_eq!(after.workers[0].name, "alpha".into());
    // Re-creating beta under a fresh inode must parse it rather than
    // resurrecting the record from a memo that outlived the file.
    save(&root, &sample("beta", 5)).unwrap();
    let again = list_snapshot(&root, Some(after)).unwrap();
    let beta = again
        .workers
        .iter()
        .find(|w| w.name == "beta".into())
        .unwrap();
    assert_eq!(beta.updated, 5);
}

#[test]
fn a_record_stored_under_an_old_filename_is_reused() {
    let root = TempRoot::new("regoldname");
    ensure_state(&root).unwrap();
    // Records written by earlier versions used the bare name as the file
    // name; reuse keys on the record's name, not the file's.
    std::fs::write(
        workers_dir(&root).join("legacy-name.json"),
        to_json(&sample("odd name", 3)),
    )
    .unwrap();
    let before = list_snapshot(&root, None).unwrap();
    assert_eq!(before.workers[0].name, "odd name".into());
    let after = list_snapshot(&root, Some(before)).unwrap();
    assert_eq!(after.workers.len(), 1);
    assert_eq!(after.workers[0].name, "odd name".into());
    assert_eq!(after.workers[0].updated, 3);
}

#[test]
fn workers_directory_wins_over_a_legacy_duplicate() {
    let root = TempRoot::new("regprec");
    ensure_state(&root).unwrap();
    let worker = Worker {
        incarnation: "".into(),
        name: "dup".into(),
        harness: "claude".into(),
        task: "x".into(),
        dir: PathBuf::from("/tmp").into(),
        session: "mx-dup".into(),
        created: 1,
        updated: 1,
        status: "running".into(),
        orchestrator: "".into(),
        parent: "".into(),
        depth: 0,
        socket: "".into(),
        model: "".into(),
        objective: "".into(),
        health: crate::registry::Health::Unknown,
        last_output_secs: None,
        turn_failures: 0,
        turn_retry_at: None,
        idle: false,
    };
    save(&root, &worker).unwrap();
    // A legacy copy with the same canonical filename and a much newer
    // timestamp must not shadow the workers/ record.
    let legacy = legacy_agents_dir(&root);
    std::fs::create_dir_all(&legacy).unwrap();
    let mut stale = worker.clone();
    stale.updated = worker.updated + 100;
    std::fs::write(
        legacy.join(format!("{}.json", file_stem(&worker.name))),
        to_json(&stale),
    )
    .unwrap();
    let listed = list(&root).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].updated, 1);
    let found = find(&root, "dup").unwrap().unwrap();
    assert_eq!(found.updated, 1);
}

#[test]
fn a_list_older_than_the_parse_does_not_revive_a_stale_record() {
    let root = TempRoot::new("regstale");
    ensure_state(&root).unwrap();
    save(&root, &sample("alpha", 1)).unwrap();
    let old = list_snapshot(&root, None).unwrap();

    let mut done = sample("alpha", 2);
    done.status = "done".into();
    save(&root, &done).unwrap();
    let mid = list_snapshot(&root, Some(old.clone())).unwrap();
    assert_eq!(mid.workers[0].status, "done".into());

    // The dashboard applied `old` (one pass behind), so the next refresh
    // hands `old` back even though the memo parsed the file during `mid`.
    // Reusing the caller's record here would show `running` again and make
    // the word oscillate once a second with nothing changing on disk.
    let after = list_snapshot(&root, Some(old)).unwrap();
    assert_eq!(after.workers[0].status, "done".into());
}

#[test]
fn a_filtered_merge_leaves_other_workers_channels_alone() {
    let root = TempRoot::new("regpartial");
    ensure_state(&root).unwrap();
    save(&root, &sample("alpha", 1)).unwrap();
    save(&root, &sample("beta", 1)).unwrap();
    write_status_channel(&root, "beta", "done").unwrap();

    let mut only_alpha: Vec<Worker> = list(&root)
        .unwrap()
        .into_iter()
        .filter(|w| &*w.name == "alpha")
        .collect();
    assert_eq!(merge_status_channels_into(&root, &mut only_alpha, false), 0);
    // beta was not in the slice: its report must survive for the pass that
    // does hold it, and the record must not have been touched.
    assert!(status_channel(&root, "beta").exists());
    assert_eq!(
        find(&root, "beta").unwrap().unwrap().status,
        "running".into()
    );

    // A full listing owns the whole status directory and may drop a
    // channel whose record is gone.
    merge_status_channels_into(&root, &mut only_alpha, true);
    assert!(!status_channel(&root, "beta").exists());
}


// ---- RG-06: the memo stamp carries the inode ----

#[test]
fn a_record_replaced_under_the_same_stamp_is_reread() {
    let root = TempRoot::new("rg06inode");
    ensure_state(&root).unwrap();
    save(&root, &sample("alpha", 1)).unwrap();
    let before = list_snapshot(&root, None).unwrap();

    let path = workers_dir(&root).join(format!("{}.json", file_stem("alpha")));
    let mtime = std::fs::metadata(&path).unwrap().modified().unwrap();
    let original = std::fs::read_to_string(&path).unwrap();
    // Same length, same mtime, different inode and different task: only
    // the inode in the stamp tells this apart from the untouched record.
    let swapped = original.replacen("task for alpha", "zzzz for alpha", 1);
    assert_eq!(swapped.len(), original.len());
    let tmp = workers_dir(&root).join("alpha-swap.tmp");
    std::fs::write(&tmp, &swapped).unwrap();
    std::fs::rename(&tmp, &path).unwrap();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_times(std::fs::FileTimes::new().set_modified(mtime))
        .unwrap();

    let after = list_snapshot(&root, Some(before)).unwrap();
    let alpha = after.workers.iter().find(|w| &*w.name == "alpha").unwrap();
    assert_eq!(&*alpha.task, "zzzz for alpha");
}

// ---- RG-05: corrupt-record warnings are once per (path, stamp) ----

#[test]
fn a_corrupt_record_warns_once_per_stamp() {
    let root = TempRoot::new("rg05warnonce");
    ensure_state(&root).unwrap();
    reset_corrupt_warning_count();
    let bad = workers_dir(&root).join("bad.json");
    std::fs::write(&bad, "not json at all").unwrap();

    let first = list_snapshot(&root, None).unwrap();
    assert!(first.workers.is_empty());
    let second = list_snapshot(&root, Some(first)).unwrap();
    assert_eq!(
        corrupt_warning_count(),
        1,
        "the same corrupt stamp warns once, not once per pass"
    );

    // A rewritten corrupt file is a new stamp: warn again.
    std::fs::write(&bad, "different garbage, longer").unwrap();
    let _third = list_snapshot(&root, Some(second)).unwrap();
    assert_eq!(corrupt_warning_count(), 2, "a new stamp re-warns");
}

/// A second file for one name (workers/ + a legacy copy) ranks onto the *same*
/// slot, so `ranked.len() == total` stops proving that every slot's file is
/// still on disk. When it hid a deleted record, the steady path emitted that
/// dead record's row again on every pass, unchanged, as a ghost line.
#[test]
fn a_duplicate_name_never_resurrects_a_vanished_record_in_a_steady_pass() {
    let root = TempRoot::new("regdupe");
    ensure_state(&root).unwrap();
    save(&root, &sample("alpha", 1)).unwrap();
    save(&root, &sample("beta", 1)).unwrap();
    let previous = list_snapshot(&root, None).unwrap();
    assert_eq!(previous.workers.len(), 2);

    // A legacy copy of `alpha` under a second file name, and beta's file gone.
    let agents = legacy_agents_dir(&root);
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(agents.join("alpha-legacy.json"), to_json(&sample("alpha", 2))).unwrap();
    std::fs::remove_file(workers_dir(&root).join(format!("{}.json", file_stem("beta")))).unwrap();

    let listing = list_snapshot(&root, Some(previous)).unwrap();
    let names: Vec<&str> = listing.workers.iter().map(|w| &*w.name).collect();
    assert_eq!(
        names,
        vec!["alpha"],
        "beta's file is gone, so its recycled slot must not be emitted"
    );
    assert!(!listing.steady, "a duplicate name sends the pass down the general path");
}
