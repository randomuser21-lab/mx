use super::*;
use crate::util::project_state_dir;
use std::fs;
use std::path::Path;

fn record(name: &str) -> Worker {
    Worker {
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
        prime_session_file: None,
        prime_session_id: None,
        mx_tools: None,
        model: String::new().into(),
        objective: String::new().into(),
        health: crate::worker::Health::Unknown,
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
