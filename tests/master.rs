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
/// that owns them, so two projects that never shared a registry both show up
/// in a single listing.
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

/// A worker spawned with `--directory` runs in a subdirectory, and the `dir`
/// it records is that cwd, not the project root: master must still group it
/// under its own project and name that project's root, or `enter` would open a
/// dashboard on an empty store.
#[test]
fn master_groups_a_directory_worker_under_its_project_root() {
    let state = state_home();
    let p = Project::new("master-dir");
    let sub = p.dir.join("sub");
    fs::create_dir_all(&sub).unwrap();
    let tmux = [("TMUX", "/tmp/tmux-1000/default,1,0")];

    let (ok, _, err) = p.run_global(
        &[
            "worker",
            "spawn",
            "--name",
            "alpha",
            "--task",
            "x",
            "--dir",
            sub.to_str().unwrap(),
        ],
        &state,
        &tmux,
    );
    assert!(ok, "{err}");

    let root = p.dir.canonicalize().unwrap();
    let (ok, json, err) = p.run_global(&["master", "--json"], &state, &[]);
    assert!(ok, "{err}");
    assert_eq!(
        json.matches("\"root\":").count(),
        1,
        "the working directory became a project of its own: {json}"
    );
    assert!(
        json.contains(&format!("\"root\":\"{}\"", root.display())),
        "the project root is missing: {json}"
    );
    assert!(json.contains("alpha"), "alpha missing: {json}");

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
