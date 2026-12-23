//! A1-4 (CLI half): a spawn surfaces the spawn engine's warnings.
//!
//! `worker::spawn` returns `Spawned.warnings`, and the CLI prints each one
//! the way mx always has (one sanitized `warning:` line on stderr, also
//! logged in `.mx/mx.log`), while `spawn-team` carries them in its JSON
//! report as `{"name":...,"warning":...}` entries (the shape pinned
//! below). The warning the plan names is an objective whose document was
//! never written; a written objective and a spawn with no objective warn
//! about nothing.
//!
//! The pins below, all through the real CLI on the fake tmux: an unwritten
//! objective warns on the pending path and the record stays `pending`
//! under `default_approve`; a clean spawn prints no warning and starts;
//! and `spawn-team` reports the same warning in the same shape.

mod common;

use common::*;
use std::fs;

/// Turn on `general.default_approve` in the fixture config, so a spawn
/// lands on the pending path without a `--approve` flag.
fn enable_default_approve(p: &Project) {
    let config = state_dir(&p.dir).join("config.toml");
    let text = fs::read_to_string(&config).unwrap();
    fs::write(
        &config,
        text.replace(
            "status_hint = false",
            "status_hint = false\ndefault_approve = true",
        ),
    )
    .unwrap();
}

/// The JSON object of one worker in a `worker list --json` line: from its
/// opening brace to the first closing brace (no field before `status`
/// carries one), so a status assertion names exactly that worker.
fn record_segment<'a>(json: &'a str, name: &str) -> &'a str {
    json.split(&format!("{{\"name\":\"{name}\""))
        .nth(1)
        .unwrap_or_else(|| panic!("{name} missing: {json}"))
        .split('}')
        .next()
        .unwrap()
}

/// An objective nobody wrote down: the CLI warns on stderr, keeps the
/// pre-existing pending prose, and records the worker as `pending` with
/// no session launched.
#[test]
fn spawn_with_unknown_objective_warns_and_stays_pending() {
    let p = Project::new("a1-spawnwarn-objective");
    write_config(&p.dir);
    enable_default_approve(&p);

    let (ok, out, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "warn-pending",
        "--task",
        "x",
        "--objective",
        "ghost-objective",
    ]);
    assert!(ok, "{err}");
    assert!(
        err.contains(
            "warning: objective `ghost-objective` has no document yet (not written yet)"
        ),
        "{err}"
    );
    assert!(out.contains("pending approval"), "{out}");
    let project_log =
        fs::read_to_string(state_dir(&p.dir).join("mx.log")).unwrap_or_default();
    assert!(
        project_log.contains("warn spawn objective `ghost-objective` has no document yet"),
        "the warning also reaches the project log: {project_log}"
    );

    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(
        record_segment(&json, "warn-pending").contains("\"status\":\"pending\""),
        "the warning must not launch the worker: {json}"
    );
    let sessions = p.fake_sessions();
    assert!(!sessions.contains("mx-warn-pending"), "{sessions}");
}

/// No warning to report: a clean spawn (and one naming a written
/// objective) prints no `warning:` line and launches normally.
#[test]
fn spawn_without_a_missing_objective_prints_no_warning() {
    let p = Project::new("a1-spawnwarn-clean");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["objective", "write", "shared-goal", "Goal: ship it"]);
    assert!(ok, "{err}");

    for (name, objective) in [("clean", None), ("goal-brief", Some("shared-goal"))] {
        let mut args = vec!["worker", "spawn", "--name", name, "--task", "x"];
        if let Some(objective) = objective {
            args.extend(["--objective", objective]);
        }
        let (ok, _, err) = p.run(&args);
        assert!(ok, "{err}");
        assert!(
            !err.contains("has no document yet") && !err.contains("warning:"),
            "a clean spawn warned: {err}"
        );
    }
    let sessions = p.fake_sessions();
    for name in ["clean", "goal-brief"] {
        assert!(sessions.contains(&format!("mx-{name}")), "{sessions}");
    }
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(
        record_segment(&json, "goal-brief").contains("\"objective\":\"shared-goal\""),
        "{json}"
    );
}

/// `spawn-team` reports the same warning in the same `{"name","warning"}`
/// shape, and a warned member stays `pending` under `default_approve`
/// without a session of its own.
#[test]
fn spawn_team_reports_the_warning_in_its_report() {
    let p = Project::new("a1-spawnwarn-team");
    write_config(&p.dir);
    enable_default_approve(&p);
    let spec = p.dir.join("t.json");
    fs::write(
        &spec,
        r#"{"objective": "ghost-objective", "workers": [{"name": "team-warn", "task": "x"}]}"#,
    )
    .unwrap();

    let (ok, out, err) = p.run(&["worker", "spawn-team", "--file", spec.to_str().unwrap()]);
    assert!(ok, "{err}\n{out}");
    assert!(
        out.contains(
            "\"warnings\":[{\"name\":\"team-warn\",\"warning\":\"objective `ghost-objective` has no document yet (not written yet)"
        ),
        "{out}"
    );
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(
        record_segment(&json, "team-warn").contains("\"status\":\"pending\""),
        "the warning must not launch the member: {json}"
    );
    let sessions = p.fake_sessions();
    assert!(!sessions.contains("mx-team-warn"), "{sessions}");
}
