mod common;

use common::*;
use std::fs;
use std::os::unix::fs::PermissionsExt;

/// The whole point of the global store: a project's workers live under
/// `MX_STATE_HOME/projects/<key>`, keyed by the canonical project path, so
/// deleting and recreating the project folder at the same location recovers
/// them. In local mode (`MX_STATE_MODE=local`, what every other test uses) the
/// record would have died with the folder.
#[test]
fn global_store_survives_project_folder_deletion() {
    let p = Project::new("global");
    let state = std::env::temp_dir().join(format!(
        "mx-global-state-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = fs::remove_dir_all(&state);
    fs::create_dir_all(&state).unwrap();

    let tmux_env = [("TMUX", "/tmp/tmux-1000/default,1,0")];
    let (ok, _, err) = p.run_global(
        &["worker", "spawn", "--name", "keep", "--task", "x"],
        &state,
        &tmux_env,
    );
    assert!(ok, "{err}");

    // Global mode must not drop a local `.mx` into the project.
    assert!(
        !p.dir.join(".mx").exists(),
        "global mode wrote a local .mx"
    );
    // The record is under the global store, not the project.
    let (ok, json, _) = p.run_global(&["worker", "list", "--json"], &state, &[]);
    assert!(ok);
    assert!(json.contains("keep"), "worker not in global store: {json}");

    // Keep the fake tmux so the recreated project can still spawn/list.
    let tmux_script = fs::read_to_string(p.dir.join("tmux")).unwrap();

    // Delete the project folder, then recreate it at the SAME path.
    fs::remove_dir_all(&p.dir).unwrap();
    assert!(!p.dir.exists());
    fs::create_dir_all(p.dir.join(".git")).unwrap();
    let fake = p.dir.join("tmux");
    fs::write(&fake, &tmux_script).unwrap();
    let mut perms = fs::metadata(&fake).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&fake, perms).unwrap();

    // The worker comes back: the global store outlived the folder.
    let (ok, json, err) = p.run_global(&["worker", "list", "--json"], &state, &[]);
    assert!(ok, "{err}");
    assert!(
        json.contains("keep"),
        "worker lost after recreating the project folder: {json}"
    );

    let _ = fs::remove_dir_all(&state);
}
