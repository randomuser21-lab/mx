use crate::common::*;
use crate::helpers::{family, has_record};
use std::fs;

/// `mx worker prune` bulk-removes finished workers. The 17-done-session wave
/// was a `kill --forget` loop, one process per worker; prune does the same
/// kill+forget in one pass, scoped to done by default and to error with
/// --failed, and --dry-run removes nothing. A real removal needs --yes
/// (see `prune_without_yes_refuses_and_removes_nothing`).
#[test]
fn prune_bulk_removes_done_and_failed_and_dry_run_removes_nothing() {
    let p = Project::new("prune");
    write_config(&p.dir);
    // Three done, two error, one still running.
    let records = [
        ("d1", "done"),
        ("d2", "done"),
        ("d3", "done"),
        ("e1", "error"),
        ("e2", "error"),
        ("r1", "running"),
    ];
    for (name, status) in records {
        write_record(
            &p.dir,
            &format!("{name}.json"),
            name,
            &format!("mx-{name}"),
            "claude",
            status,
            "x",
            "",
        );
    }

    // --dry-run previews the done set and removes nothing.
    let (ok, out, err) = p.run(&["worker", "prune", "--dry-run"]);
    assert!(ok, "{err}");
    for name in ["d1", "d2", "d3"] {
        assert!(out.contains(name), "dry-run missed {name}: {out}");
    }
    assert!(!out.contains("e1"), "dry-run listed an error worker: {out}");
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    for (name, _) in records {
        assert!(
            json.contains(&format!("\"name\":\"{name}\"")),
            "dry-run removed {name}: {json}"
        );
    }

    // Default prune removes the done workers and keeps error + running.
    let (ok, _, err) = p.run(&["worker", "prune", "--yes"]);
    assert!(ok, "{err}");
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    for name in ["d1", "d2", "d3"] {
        assert!(
            !json.contains(&format!("\"name\":\"{name}\"")),
            "prune kept {name}: {json}"
        );
    }
    for name in ["e1", "e2", "r1"] {
        assert!(
            json.contains(&format!("\"name\":\"{name}\"")),
            "prune removed {name}: {json}"
        );
    }
    // The record file is gone too, not just the listing.
    assert!(!state_dir(&p.dir).join("workers/d1.json").exists());

    // --failed clears the error workers and leaves the running one.
    let (ok, _, err) = p.run(&["worker", "prune", "--failed", "--yes"]);
    assert!(ok, "{err}");
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(!json.contains("\"name\":\"e1\""), "{json}");
    assert!(!json.contains("\"name\":\"e2\""), "{json}");
    assert!(
        json.contains("\"name\":\"r1\""),
        "prune --failed took the running worker: {json}"
    );
}

/// `--yes` gate: a bare prune (or a filtered prune without --yes) is
/// refused with an error and removes nothing; --dry-run only lists (with
/// or without --yes); --yes alone performs the removal.
#[test]
fn prune_without_yes_refuses_and_removes_nothing() {
    let p = Project::new("prune-yes-gate");
    write_config(&p.dir);
    write_record(&p.dir, "d1.json", "d1", "mx-d1", "claude", "done", "x", "");
    write_record(&p.dir, "e1.json", "e1", "mx-e1", "claude", "error", "x", "");

    // Bare prune refuses explicitly and removes nothing.
    let (ok, out, err) = p.run(&["worker", "prune"]);
    assert!(!ok, "bare prune must refuse without --yes: {out} {err}");
    assert!(err.contains("--yes"), "refusal must name --yes: {err}");
    assert!(
        err.contains("--dry-run"),
        "refusal must name --dry-run: {err}"
    );
    // A filtered prune without --yes refuses the same way.
    let (ok, _, err) = p.run(&["worker", "prune", "--failed"]);
    assert!(!ok, "prune --failed without --yes must refuse: {err}");
    assert!(err.contains("--yes"), "refusal must name --yes: {err}");
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    for name in ["d1", "e1"] {
        assert!(
            json.contains(&format!("\"name\":\"{name}\"")),
            "refused prune removed {name}: {json}"
        );
    }
    assert!(state_dir(&p.dir).join("workers/d1.json").exists());

    // --dry-run alone lists and removes nothing, and --yes does not turn
    // a dry run into a removal.
    for args in [
        vec!["worker", "prune", "--dry-run"],
        vec!["worker", "prune", "--dry-run", "--yes"],
    ] {
        let (ok, out, err) = p.run(&args);
        assert!(ok, "{err}");
        assert!(out.contains("would prune 1 worker(s):"), "{out}");
        assert!(out.contains("d1"), "{out}");
        assert!(
            state_dir(&p.dir).join("workers/d1.json").exists(),
            "dry run removed d1"
        );
    }

    // --yes alone executes the default (done) prune.
    let (ok, out, err) = p.run(&["worker", "prune", "--yes"]);
    assert!(ok, "{err}");
    assert!(out.contains("d1 pruned"), "{out}");
    assert!(out.contains("pruned 1 worker(s)"), "{out}");
    assert!(!state_dir(&p.dir).join("workers/d1.json").exists());
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(!json.contains("\"name\":\"d1\""), "{json}");
    assert!(
        json.contains("\"name\":\"e1\""),
        "default prune took e1: {json}"
    );
}

/// LC-06: a done parent with a still-running child -- the dry-run lists
/// only the workers the prune will really take (the done parent and the
/// done child, each selected in its own right) and names the living
/// descendant as skipped; the real run leaves that descendant alive and
/// counts only the records actually removed.
#[test]
fn prune_excludes_and_names_a_living_descendant_of_a_done_parent() {
    let p = Project::new("prune-tree");
    write_config(&p.dir);
    // A real parent with two children: one still running, one done. The
    // parent itself reports done, so the default prune scope selects the
    // done pair and must leave the running child (and its session) alone.
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "parent", "--task", "x"]);
    assert!(ok, "{err}");
    for name in ["child", "donekid"] {
        let (ok, _, err) = p.run_env(
            &["worker", "spawn", "--name", name, "--task", "x"],
            &[("MX_AGENT", "parent")],
        );
        assert!(ok, "{err}");
    }
    for name in ["parent", "donekid"] {
        let (ok, _, err) = p.run(&["worker", "status", name, "done"]);
        assert!(ok, "{err}");
    }
    // Parent linkage by hand: a test runner under a real tty resolves the
    // spawner by pane (SPEC-02) and ignores `MX_AGENT`, so the env-spawned
    // children would be roots. The on-disk records are the fixture here.
    for name in ["child", "donekid"] {
        let record = fs::read_dir(state_dir(&p.dir).join("workers"))
            .unwrap()
            .flatten()
            .map(|entry| entry.path())
            .find(|path| {
                fs::read_to_string(path)
                    .is_ok_and(|text| text.contains(&format!("\"name\": \"{name}\"")))
            })
            .expect("child record must exist");
        let text = fs::read_to_string(&record).unwrap();
        let text = text.replacen("\"parent\": \"\"", "\"parent\": \"parent\"", 1);
        assert!(text.contains("\"parent\": \"parent\""), "{text}");
        fs::write(&record, text).unwrap();
    }

    let (ok, out, err) = p.run(&["worker", "prune", "--dry-run"]);
    assert!(ok, "{err}");
    assert!(out.contains("would prune 2 worker(s):"), "{out}");
    // The would-prune list (before the skip heading) must not contain the
    // living child; the skip section names it with its status.
    let (affected, skipped) = out
        .split_once("would skip")
        .unwrap_or_else(|| panic!("dry-run must name skipped descendants: {out}"));
    assert!(affected.contains("parent"), "{out}");
    assert!(affected.contains("donekid"), "{out}");
    assert!(
        !affected.contains("child"),
        "dry-run listed the living child as affected: {out}"
    );
    assert!(skipped.contains("child (running)"), "{out}");
    // Nothing was removed by the preview.
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    for name in ["parent", "child", "donekid"] {
        assert!(
            json.contains(&format!("\"name\":\"{name}\"")),
            "dry-run removed {name}: {json}"
        );
    }

    let (ok, out, err) = p.run(&["worker", "prune", "--yes"]);
    assert!(ok, "{err}");
    assert!(out.contains("parent pruned"), "{out}");
    assert!(out.contains("donekid pruned"), "{out}");
    assert!(
        out.contains("skipped descendant child (running)"),
        "the living descendant was cascaded over silently: {out}"
    );
    // The counter is the real removal count: parent + donekid, no
    // double-count of the selected descendant, no credit for `child`.
    assert!(out.contains("pruned 2 worker(s)"), "{out}");
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(!json.contains("\"name\":\"parent\""), "{json}");
    assert!(!json.contains("\"name\":\"donekid\""), "{json}");
    assert!(
        json.contains("\"name\":\"child\""),
        "prune took the living child: {json}"
    );
    // The living descendant's session was never closed.
    let sessions = p.fake_sessions();
    assert!(
        sessions.contains("mx-child"),
        "living descendant session closed: {sessions}"
    );
    assert!(!sessions.contains("mx-parent"), "{sessions}");
}

/// Prune run by a worker narrows to its descendants, all of them, and says so.
#[test]
fn prune_by_a_worker_is_narrowed_to_its_descendants() {
    let p = Project::new("prune-rights");
    family(&p, "done");
    let (ok, out, err) = p.run_env(&["worker", "prune", "--yes"], &[("MX_WORKER", "lead")]);
    assert!(ok, "{err}");
    assert!(out.contains("pruned 2 worker(s)"), "{out}");
    assert!(err.contains("only its own descendants"), "{err}");
    assert!(has_record(&p, "lead") && has_record(&p, "other"));
    let (ok, out, err) = p.run_env(&["worker", "prune", "--yes"], &[("MX_WORKER", "ghost")]);
    assert!(ok, "{err}");
    assert!(out.contains("no matching workers"), "{out}");
}

/// One worker that cannot be removed does not keep the others, and the command
/// still fails.
#[test]
fn prune_goes_on_after_a_failure() {
    let p = Project::new("prune-failure");
    family(&p, "done");
    // A file where the transcript directory goes cannot be removed as one.
    let transcripts = state_dir(&p.dir).join("omp/sessions");
    fs::create_dir_all(&transcripts).unwrap();
    fs::write(transcripts.join("mx-leaf"), "").unwrap();
    let (ok, out, err) = p.run(&["worker", "prune", "--yes"]);
    assert!(!ok, "{out}");
    assert!(out.contains("failed leaf"), "{out}");
    assert!(out.contains("pruned 3 worker(s)"), "{out}");
    assert!(err.contains("1 worker(s) could not be pruned"), "{err}");
    assert!(has_record(&p, "leaf") && !has_record(&p, "other"));
}
