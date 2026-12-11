//! A1-4: `spawn_worker` must surface the spawn engine's warnings.
//!
//! `worker::spawn` already returns `Spawned.warnings` (post-session
//! warnings on the launched path; before this item the pending path
//! returned an empty list and the MCP handler discarded the field on
//! both paths, so a caller saw a plain success sentence either way).
//! The handler now appends a JSON summary in the `spawn_team` shape:
//! `warnings` always present (empty array when there are none, as
//! `TeamSpawned::to_json` does) with `{"name":...,"warning":...}`
//! entries. The engine also computes the one pre-session warning the
//! plan names: an objective whose document was never written, which
//! used to be silent everywhere except inside the worker's brief.
//!
//! The pins below, all through the real MCP dispatch on the fake tmux:
//! an unwritten objective warns on the pending path and the record
//! stays `pending` under `default_approve`; a clean spawn reports
//! `"warnings":[]` with no warning entries and no extra prose; a
//! written objective does not warn; and `spawn_worker`/`spawn_team`
//! expose the same warning in the same shape for the same scenario.

mod common;

use common::*;
use std::fs;

/// Turn on `general.default_approve` in the fixture config (the local
/// copy of the helper in tests/mcp.rs: every integration crate builds
/// its own test binary, so helpers are not shared between files).
fn enable_default_approve(p: &Project) {
    let config = p.dir.join(".mx/config.toml");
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

/// An objective nobody wrote down: the MCP response carries the warning
/// (`spawn_team` item shape), the pre-existing pending prose is kept,
/// and the record is still `pending` with no session launched.
#[test]
fn mcp_spawn_worker_with_unknown_objective_warns_and_stays_pending() {
    let p = Project::new("a1-spawnwarn-objective");
    write_config(&p.dir);
    enable_default_approve(&p);

    let request = concat!(
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{",
        "\"name\":\"spawn_worker\",\"arguments\":{\"name\":\"warn-pending\",\"task\":\"x\",\"objective\":\"ghost-objective\"}}}\n"
    );
    let out = mcp_call(&p, &[], request);
    assert!(out.contains("\"isError\":false"), "{out}");
    // The prose line existing clients read is unchanged and first.
    assert!(
        out.contains("Recorded `warn-pending` as pending approval"),
        "{out}"
    );
    assert!(out.contains(r#"\"status\":\"pending\""#), "{out}");
    // The warning is a `spawn_team`-shaped entry: name + warning, and
    // the wording names the slug and the missing document.
    assert!(
        out.contains(
            r#"\"warnings\":[{\"name\":\"warn-pending\",\"warning\":\"objective `ghost-objective` has no document yet (not written yet)"#
        ),
        "{out}"
    );

    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(
        record_segment(&json, "warn-pending").contains("\"status\":\"pending\""),
        "the warning must not launch the worker: {json}"
    );
    let sessions = p.fake_sessions();
    assert!(!sessions.contains("mx-warn-pending"), "{sessions}");
}

/// No objective, no post-session failure: the launch path reports the
/// same field, present and empty, and nothing resembling a warning.
#[test]
fn mcp_spawn_worker_without_warning_reports_empty_warnings() {
    let p = Project::new("a1-spawnwarn-clean");
    write_config(&p.dir);

    let request = concat!(
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{",
        "\"name\":\"spawn_worker\",\"arguments\":{\"name\":\"clean\",\"task\":\"x\"}}}\n"
    );
    let out = mcp_call(&p, &[], request);
    assert!(out.contains("\"isError\":false"), "{out}");
    assert!(
        out.contains("Started `clean` in session mx-clean using claude."),
        "{out}"
    );
    // `spawn_team` always carries the field; so does `spawn_worker`:
    // present, empty, and no `warning` entry anywhere in the response.
    assert!(out.contains(r#"\"warnings\":[]"#), "{out}");
    assert!(!out.contains(r#"\"warning\":"#), "{out}");
    assert!(!out.contains("has no document yet"), "{out}");

    let sessions = p.fake_sessions();
    assert!(sessions.contains("mx-clean"), "{sessions}");
}

/// A written objective is not a warning: the document exists, so the
/// spawn that names it reports the field empty (also under
/// `default_approve`, i.e. on the pending path).
#[test]
fn mcp_spawn_worker_with_written_objective_has_no_warning() {
    let p = Project::new("a1-spawnwarn-written");
    write_config(&p.dir);
    enable_default_approve(&p);
    let (ok, _, err) = p.run(&["objective", "write", "shared-goal", "Goal: ship it"]);
    assert!(ok, "{err}");

    let request = concat!(
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{",
        "\"name\":\"spawn_worker\",\"arguments\":{\"name\":\"goal-brief\",\"task\":\"x\",\"objective\":\"shared-goal\"}}}\n"
    );
    let out = mcp_call(&p, &[], request);
    assert!(out.contains("\"isError\":false"), "{out}");
    assert!(out.contains(r#"\"warnings\":[]"#), "{out}");
    assert!(!out.contains("has no document yet"), "{out}");

    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    let segment = record_segment(&json, "goal-brief");
    assert!(segment.contains("\"status\":\"pending\""), "{json}");
    assert!(
        segment.contains("\"objective\":\"shared-goal\""),
        "{segment}"
    );
}

/// Parity of form, same scenario: one unwritten objective through both
/// spawn tools. Both responses carry `warnings` as a list of
/// `{"name":...,"warning":...}` objects with the same warning wording;
/// the only difference is the worker each entry is attributed to.
/// `spawn_team` serves the report twice on the wire (text block and
/// `structuredContent`), so both spellings are pinned there.
#[test]
fn spawn_worker_and_spawn_team_share_the_warning_shape() {
    let p = Project::new("a1-spawnwarn-parity");
    write_config(&p.dir);
    enable_default_approve(&p);

    let solo = concat!(
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{",
        "\"name\":\"spawn_worker\",\"arguments\":{\"name\":\"solo-warn\",\"task\":\"x\",\"objective\":\"ghost-objective\"}}}\n"
    );
    let out_solo = mcp_call(&p, &[], solo);
    assert!(out_solo.contains("\"isError\":false"), "{out_solo}");
    assert!(
        out_solo.contains(
            r#"\"warnings\":[{\"name\":\"solo-warn\",\"warning\":\"objective `ghost-objective` has no document yet (not written yet)"#
        ),
        "{out_solo}"
    );

    let team = "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{\"name\":\"spawn_team\",\"arguments\":{\"objective\":\"ghost-objective\",\"workers\":[{\"name\":\"team-warn\",\"task\":\"x\"}]}}}\n";
    let out_team = mcp_call(&p, &[], team);
    assert!(out_team.contains("\"isError\":false"), "{out_team}");
    assert!(
        out_team.contains(
            r#""warnings":[{"name":"team-warn","warning":"objective `ghost-objective` has no document yet (not written yet)"#
        ),
        "structured form: {out_team}"
    );
    assert!(
        out_team.contains(
            r#"\"warnings\":[{\"name\":\"team-warn\",\"warning\":\"objective `ghost-objective` has no document yet (not written yet)"#
        ),
        "text form: {out_team}"
    );

    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    for name in ["solo-warn", "team-warn"] {
        assert!(
            record_segment(&json, name).contains("\"status\":\"pending\""),
            "{name} must stay pending under default_approve: {json}"
        );
    }
    let sessions = p.fake_sessions();
    assert!(!sessions.contains("mx-solo-warn"), "{sessions}");
    assert!(!sessions.contains("mx-team-warn"), "{sessions}");
}
