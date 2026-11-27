mod common;

use common::*;
use std::fs;

/// A fresh, process-unique global state home so parallel tests never share a
/// store.
fn state_home() -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "mx-master-state-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// `mx master` reads the one global store and groups workers by the project
/// root each record carries, so two projects that never shared a registry both
/// show up in a single listing.
#[test]
fn master_lists_workers_from_every_project() {
    let state = state_home();
    let a = Project::new("master-a");
    let b = Project::new("master-b");
    let tmux = [("TMUX", "/tmp/tmux-1000/default,1,0")];

    let (ok, _, err) = a.run_global(
        &["worker", "spawn", "--name", "alpha", "--task", "x"],
        &state,
        &tmux,
    );
    assert!(ok, "{err}");
    let (ok, _, err) = b.run_global(
        &["worker", "spawn", "--name", "beta", "--task", "y"],
        &state,
        &tmux,
    );
    assert!(ok, "{err}");

    // --json names both projects and both workers.
    let (ok, json, err) = a.run_global(&["master", "--json"], &state, &[]);
    assert!(ok, "{err}");
    assert!(json.contains("alpha"), "alpha missing: {json}");
    assert!(json.contains("beta"), "beta missing: {json}");
    assert!(json.contains("\"root\""), "no root key: {json}");

    // --list is the human view and also carries both.
    let (ok, list, err) = a.run_global(&["master", "--list"], &state, &[]);
    assert!(ok, "{err}");
    assert!(list.contains("alpha") && list.contains("beta"), "{list}");

    let _ = fs::remove_dir_all(&state);
}

/// An empty store is not an error: master prints an empty array and succeeds.
#[test]
fn master_on_empty_store_is_empty_json() {
    let state = state_home();
    let p = Project::new("master-empty");
    let (ok, json, err) = p.run_global(&["master", "--json"], &state, &[]);
    assert!(ok, "{err}");
    assert_eq!(json.trim(), "[]");
    let _ = fs::remove_dir_all(&state);
}
