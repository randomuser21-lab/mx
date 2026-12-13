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

    // Two projects, two workers dirs: search every one, not just the first
    // `read_dir` happens to yield (its order is arbitrary, so picking one made
    // this test pass or fail by luck).
    let beta_record = fs::read_dir(state.join("projects"))
        .unwrap()
        .flatten()
        .map(|p| p.path().join("workers"))
        .filter(|w| w.is_dir())
        .flat_map(|w| {
            fs::read_dir(w)
                .unwrap()
                .flatten()
                .map(|e| e.path())
                .collect::<Vec<_>>()
        })
        .find(|p| {
            p.extension().and_then(|x| x.to_str()) == Some("json")
                && fs::read_to_string(p)
                    .is_ok_and(|s| s.contains("\"name\": \"beta\""))
        })
        .expect("beta record missing");
    let beta_json = fs::read_to_string(&beta_record).unwrap();
    fs::write(
        &beta_record,
        beta_json.replace("\"name\": \"beta\"", "\"name\": \"项目\""),
    )
    .unwrap();

    // --json names both projects and both workers.
    let (ok, json, err) = a.run_global(&["master", "--json"], &state, &[]);
    assert!(ok, "{err}");
    assert!(json.contains("alpha"), "alpha missing: {json}");
    assert!(json.contains("项目"), "项目 missing: {json}");
    assert!(json.contains("\"root\""), "no root key: {json}");
    // The worker objects are the `mx worker list --json` view, not the raw
    // record: the derived fields are present and the on-disk ones are not, so
    // `master --json` cannot report `running` where every other surface says
    // the derived `waiting`.
    assert!(json.contains("\"has_outbox\""), "raw record leaked: {json}");
    assert!(!json.contains("\"version\""), "raw record leaked: {json}");

    // --list is the human view and also carries both.
    let (ok, list, err) = a.run_global(&["master", "--list"], &state, &[]);
    assert!(ok, "{err}");
    assert!(list.contains("alpha") && list.contains("项目"), "{list}");
    let alpha_line = list.lines().find(|l| l.contains("alpha")).unwrap();
    let beta_line = list.lines().find(|l| l.contains("项目")).unwrap();
    let alpha_w = alpha_line[..alpha_line.find('x').unwrap()].chars().count();
    let beta_w = beta_line[..beta_line.find('y').unwrap()].chars().count();
    assert_eq!(alpha_w - 2, beta_w, "CJK name misaligned --list: {list}");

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

/// A hostile global store can plant a symlink or an oversized file where a
/// record is expected. `scan()` reads every record through `read_record`, whose
/// symlink and 1 MiB guards must reject both: a symlink to /dev/zero or a
/// multi-megabyte file would otherwise hang the interactive master. The good
/// record still lists, and the run finishes (a hang would never return).
#[test]
fn master_skips_symlink_and_oversized_records() {
    let state = state_home();
    let a = Project::new("master-guard");
    let tmux = [("TMUX", "/tmp/tmux-1000/default,1,0")];

    let (ok, _, err) = a.run_global(
        &["worker", "spawn", "--name", "alpha", "--task", "x"],
        &state,
        &tmux,
    );
    assert!(ok, "{err}");

    // The store is keyed by project path; find the one workers dir the spawn
    // created and plant the two hostile entries beside the real record.
    let projects = state.join("projects");
    let workers = fs::read_dir(&projects)
        .unwrap()
        .flatten()
        .map(|p| p.path().join("workers"))
        .find(|w| w.is_dir())
        .expect("no workers dir in the global store");

    // A symlink is not a regular file: read_record refuses it before any read.
    std::os::unix::fs::symlink("/dev/zero", workers.join("evil.json")).unwrap();
    // An oversized regular file is refused on its metadata length.
    fs::write(workers.join("big.json"), vec![b'x'; (1 << 20) + 1]).unwrap();

    let (ok, json, err) = a.run_global(&["master", "--json"], &state, &[]);
    assert!(ok, "{err}");
    assert!(json.contains("alpha"), "the good record vanished: {json}");
    assert!(
        json.matches("\"name\":").count() == 1,
        "a hostile record was read: {json}"
    );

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

/// A worker records its working directory on the record, and a restricted worker
/// can spawn a child with a `--directory` that carries terminal escape codes.
/// `mx master --list` prints the project header from that record-derived root,
/// so the header must be sanitized like every other record field: a raw ESC
/// would type escape codes onto the orchestrator's terminal.
#[test]
fn master_list_sanitizes_a_record_derived_project_root() {
    let state = state_home();
    let a = Project::new("master-sanitize");
    let tmux = [("TMUX", "/tmp/tmux-1000/default,1,0")];

    let (ok, _, err) = a.run_global(
        &["worker", "spawn", "--name", "alpha", "--task", "x"],
        &state,
        &tmux,
    );
    assert!(ok, "{err}");

    // Plant an escape code in the record's `dir` as a JSON `\u001b` escape so
    // the record still parses. The store's own `root` marker is removed first,
    // so master has to fall back to the records; no ancestor's store matches
    // that `dir`, so it becomes the reported root and is printed in the header.
    let workers = fs::read_dir(state.join("projects"))
        .unwrap()
        .flatten()
        .map(|p| p.path().join("workers"))
        .find(|w| w.is_dir())
        .expect("workers dir missing");
    if let Some(store) = workers.parent() {
        let _ = fs::remove_file(store.join("root"));
    }
    let record = fs::read_dir(&workers)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| p.extension().and_then(|x| x.to_str()) == Some("json"))
        .expect("record missing");
    let body = fs::read_to_string(&record).unwrap();
    let key = "\"dir\": \"";
    let start = body.find(key).unwrap() + key.len();
    let end = start + body[start..].find('"').unwrap();
    let mut planted = String::with_capacity(body.len() + 16);
    planted.push_str(&body[..start]);
    planted.push_str("/tmp/\\u001b[31mevil");
    planted.push_str(&body[end..]);
    fs::write(&record, planted).unwrap();

    let (ok, list, err) = a.run_global(&["master", "--list"], &state, &[]);
    assert!(ok, "{err}");
    assert!(list.contains("alpha"), "the good worker vanished: {list}");
    assert!(
        !list.contains('\u{1b}'),
        "a record-derived path leaked an escape code into --list: {list:?}"
    );

    let _ = fs::remove_dir_all(&state);
}

/// An unknown flag is a usage error, not a fallthrough to the interactive TUI:
/// `mx master --jsn` must fail instead of opening a screen.
#[test]
fn master_rejects_unknown_flags() {
    let state = state_home();
    let p = Project::new("master-flags");
    let (ok, _, err) = p.run_global(&["master", "--jsn"], &state, &[]);
    assert!(!ok, "an unknown flag opened the TUI instead of failing");
    assert!(err.contains("unknown option `--jsn`"), "{err}");
    let _ = fs::remove_dir_all(&state);
}

/// The store directory that holds a record naming `worker`. A store key is a
/// hash of the project path, so a test finds a project's store by content.
fn store_of(state: &std::path::Path, worker: &str) -> std::path::PathBuf {
    fs::read_dir(state.join("projects"))
        .unwrap()
        .flatten()
        .map(|p| p.path())
        .find(|dir| {
            fs::read_dir(dir.join("workers")).is_ok_and(|files| {
                files.flatten().any(|f| {
                    f.path().extension().and_then(|x| x.to_str()) == Some("json")
                        && fs::read_to_string(f.path())
                            .is_ok_and(|s| s.contains(&format!("\"name\": \"{worker}\"")))
                })
            })
        })
        .expect("no store holds that worker")
}

/// Rewrite the `dir` field of a record body, so a test can plant a store whose
/// records claim any working directory without spawning anything.
fn with_dir(body: &str, dir: &str) -> String {
    let key = "\"dir\": \"";
    let start = body.find(key).expect("record has no dir") + key.len();
    let end = start + body[start..].find('"').unwrap();
    let mut out = String::with_capacity(body.len() + dir.len());
    out.push_str(&body[..start]);
    out.push_str(dir);
    out.push_str(&body[end..]);
    out
}

/// A worker spawned into a *different* project must stay in its own project's
/// group. Grouping follows the store directory, and the root comes from the
/// store's own `root` marker, so the foreign `dir` cannot rename the group or
/// make `enter` open the other project.
#[test]
fn master_keeps_a_worker_launched_into_another_project() {
    let state = state_home();
    let a = Project::new("master-xdir-a");
    let b = Project::new("master-xdir-b");
    let tmux = [("TMUX", "/tmp/tmux-1000/default,1,0")];

    // B has a store of its own. The spawn creates it; the forget deletes the
    // record but leaves the store directory and its root marker behind, so B
    // is a project with no workers — exactly the store that used to be
    // invisible and then got a foreign root.
    let (ok, _, err) = b.run_global(
        &["worker", "spawn", "--name", "gone", "--task", "y"],
        &state,
        &tmux,
    );
    assert!(ok, "{err}");
    let b_store = store_of(&state, "gone");
    let (ok, _, err) = b.run_global(&["worker", "kill", "gone", "--forget"], &state, &tmux);
    assert!(ok, "{err}");
    assert!(
        b_store.join("root").is_file(),
        "B's store did not record its own root: {b_store:?}"
    );
    let b_root = b.dir.canonicalize().unwrap();

    // A's worker runs inside B: its own `dir` names another project entirely.
    let (ok, _, err) = a.run_global(
        &[
            "worker",
            "spawn",
            "--name",
            "alpha",
            "--task",
            "x",
            "--dir",
            b_root.to_str().unwrap(),
        ],
        &state,
        &tmux,
    );
    assert!(ok, "{err}");

    let a_root = a.dir.canonicalize().unwrap();
    let (ok, json, err) = a.run_global(&["master", "--json"], &state, &[]);
    assert!(ok, "{err}");
    assert_eq!(
        json.matches("\"root\":").count(),
        1,
        "the foreign working directory became a project: {json}"
    );
    assert!(
        json.contains(&format!("\"root\":\"{}\"", a_root.display())),
        "the group is not named after A's root: {json}"
    );
    assert!(json.contains("alpha"), "alpha missing: {json}");

    let _ = fs::remove_dir_all(&state);
}

/// Two workers of one project, one of them running somewhere the store has no
/// ancestor for: master still names the project's root, and does so the same way
/// on every scan. Without the marker the root is recovered from the records,
/// and that recovery must not depend on which record the directory walk yielded
/// first.
#[test]
fn master_names_one_root_when_a_worker_runs_outside_the_project() {
    let state = state_home();
    let p = Project::new("master-xdir-stable");
    let outside = Project::new("master-xdir-outside");
    let tmux = [("TMUX", "/tmp/tmux-1000/default,1,0")];
    let sub = p.dir.join("sub");
    fs::create_dir_all(&sub).unwrap();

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
    let (ok, _, err) = p.run_global(
        &[
            "worker",
            "spawn",
            "--name",
            "beta",
            "--task",
            "y",
            "--dir",
            outside.dir.to_str().unwrap(),
        ],
        &state,
        &tmux,
    );
    assert!(ok, "{err}");

    let root = p.dir.canonicalize().unwrap();
    let store = store_of(&state, "alpha");
    // Once with the store's marker, once without: the marker is the fast path,
    // the walk over the records is the fallback, and both must name one root.
    for marker in [true, false] {
        if !marker {
            fs::remove_file(store.join("root")).unwrap();
        }
        for round in 0..3 {
            let (ok, json, err) = p.run_global(&["master", "--json"], &state, &[]);
            assert!(ok, "{err}");
            assert_eq!(
                json.matches("\"root\":").count(),
                1,
                "marker={marker} round={round}: the outside directory became a project: {json}"
            );
            assert!(
                json.contains(&format!("\"root\":\"{}\"", root.display())),
                "marker={marker} round={round}: the project root is missing: {json}"
            );
            assert!(
                json.contains("alpha") && json.contains("beta"),
                "marker={marker} round={round}: a worker vanished: {json}"
            );
        }
    }

    let _ = fs::remove_dir_all(&state);
}

/// A store written before the marker existed (or by hand) has no root file and
/// no record whose `dir` sits under it. It still lists as one project, and its
/// root is the smallest `dir` of the group rather than whichever record the
/// directory walk happened to return first.
#[test]
fn master_recovers_a_stable_root_for_a_markerless_store() {
    let state = state_home();
    let p = Project::new("master-xdir-markerless");
    let tmux = [("TMUX", "/tmp/tmux-1000/default,1,0")];
    let (ok, _, err) = p.run_global(
        &["worker", "spawn", "--name", "alpha", "--task", "x"],
        &state,
        &tmux,
    );
    assert!(ok, "{err}");
    let body = fs::read_to_string(
        fs::read_dir(store_of(&state, "alpha").join("workers"))
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .find(|f| f.extension().and_then(|x| x.to_str()) == Some("json"))
            .unwrap(),
    )
    .unwrap();

    // A store with records pointing two different places, none of them the
    // project this store is keyed on.
    let legacy = state.join("projects").join("legacy-store");
    fs::create_dir_all(legacy.join("workers")).unwrap();
    fs::write(
        legacy.join("workers").join("zz.json"),
        with_dir(&body, "/tmp/mx-legacy-zz"),
    )
    .unwrap();
    fs::write(
        legacy.join("workers").join("aa.json"),
        with_dir(&body, "/tmp/mx-legacy-aa"),
    )
    .unwrap();

    for round in 0..3 {
        let (ok, json, err) = p.run_global(&["master", "--json"], &state, &[]);
        assert!(ok, "{err}");
        assert!(
            json.contains("\"root\":\"/tmp/mx-legacy-aa\""),
            "round={round}: the recovering root is not the smallest dir: {json}"
        );
        assert!(
            !json.contains("\"root\":\"/tmp/mx-legacy-zz\""),
            "round={round}: a record won by directory order: {json}"
        );
    }

    let _ = fs::remove_dir_all(&state);
}

/// The store's `root` marker is a hint, never an authority: a marker that names
/// another directory (project moved, store copied, file edited by hand) must not
/// rename the group, reorder it or become the `--root` behind `enter`. It is
/// accepted only when the root it names is the project whose store this is;
/// otherwise the root is recovered from the records.
#[test]
fn master_ignores_a_root_marker_that_belongs_to_another_store() {
    let state = state_home();
    let p = Project::new("master-stale-marker");
    let tmux = [("TMUX", "/tmp/tmux-1000/default,1,0")];
    let (ok, _, err) = p.run_global(
        &["worker", "spawn", "--name", "alpha", "--task", "x"],
        &state,
        &tmux,
    );
    assert!(ok, "{err}");

    let store = fs::read_dir(state.join("projects"))
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .find(|path| path.join("workers").is_dir())
        .expect("store directory missing");
    fs::write(store.join("root"), "/tmp/not-this-project").unwrap();

    let (ok, json, err) = p.run_global(&["master", "--json"], &state, &[]);
    assert!(ok, "{err}");
    let root = p.dir.canonicalize().unwrap();
    assert!(
        json.contains(&format!("\"root\":\"{}\"", root.display())),
        "a stale marker renamed the group: {json}"
    );
    assert!(
        !json.contains("/tmp/not-this-project"),
        "a stale marker became the project root: {json}"
    );

    let _ = fs::remove_dir_all(&state);
}
