//! A1-1: MCP `list_workers` views, fleet counters and per-record
//! `attention`.
//!
//! `view=compact` drops the long repeated record fields (`task`, `dir`,
//! `session`, `created`, `orchestrator`, `socket`, `mx_tools`, `model`);
//! the default `full` keeps every presentation field. Both views carry
//! `by_status` / `by_health` counters (over the returned workers, after
//! refresh -- see `counts_basis`) and a per-record `attention` word, and
//! a `health_reason` whenever the health is `Health::Error` (the CLI
//! `--json` line reports the health word only; that surface is unchanged).

mod common;

use common::*;
use std::fs;

/// One MCP `list_workers` call with `arguments` as raw JSON object body.
fn list_call(p: &Project, envs: &[(&str, &str)], arguments: &str) -> String {
    let mut request = String::from(
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",",
    );
    request.push_str("\"params\":{\"name\":\"list_workers\",\"arguments\":{");
    request.push_str(arguments);
    request.push_str("}}}\n");
    mcp_call(p, envs, &request)
}

/// The raw MCP line holds the tool JSON twice (escaped `text` content and
/// `structuredContent`); unescaping the quotes makes the fields inside
/// both readable with the same substrings the CLI `--json` line carries.
fn plain(out: &str) -> String {
    out.replace("\\\"", "\"")
}

/// The record object for `name`, from its `"name"` key to its closing
/// brace. Fixture values carry no `}` of their own, and a record has no
/// nested object, so the first brace closes it.
fn record_slice<'a>(out: &'a str, name: &str) -> &'a str {
    let start = out
        .find(&format!("\"name\":\"{name}\""))
        .unwrap_or_else(|| panic!("record {name} missing: {out}"));
    let rest = &out[start..];
    let end = rest.find('}').unwrap_or_else(|| panic!("record {name} unclosed: {out}"));
    &rest[..=end]
}

/// Compact omits exactly the long repeated fields; full (the default)
/// keeps them all. Counters and `attention` ride along in both views.
#[test]
fn compact_omits_the_long_fields_full_keeps_them() {
    let p = Project::new("a1-list-views");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "runner",
        "--task",
        "a long repeated task that compact must not repeat",
    ]);
    assert!(ok, "{err}");
    outbox_append(&p, "runner", "{\"who\":\"runner\"}\n");

    let compact = plain(&list_call(&p, &[], "\"view\":\"compact\""));
    assert!(compact.contains("\"isError\":false"), "{compact}");
    assert!(compact.contains("\"view\":\"compact\""), "{compact}");
    assert!(compact.contains("\"count\":1"), "{compact}");
    assert!(compact.contains("\"truncated\":false"), "{compact}");
    assert!(
        compact.contains("\"counts_basis\":\"post_refresh_returned\""),
        "{compact}"
    );
    assert!(compact.contains("\"by_status\":{\"running\":1}"), "{compact}");
    assert!(compact.contains("\"by_health\":{\"ok\":1}"), "{compact}");

    let record = record_slice(&compact, "runner");
    for kept in [
        "\"harness\":",
        "\"updated\":",
        "\"status\":\"running\"",
        "\"parent\":",
        "\"depth\":",
        "\"has_outbox\":true",
        "\"objective\":",
        "\"health\":\"ok\"",
        "\"idle\":",
        "\"last_output_secs\":",
        "\"attention\":\"wait\"",
    ] {
        assert!(record.contains(kept), "compact record lacks {kept}: {record}");
    }
    for omitted in [
        "\"task\":",
        "\"dir\":",
        "\"session\":",
        "\"created\":",
        "\"orchestrator\":",
        "\"socket\":",
        "\"mx_tools\":",
        "\"model\":",
        "\"health_reason\":",
    ] {
        assert!(
            !record.contains(omitted),
            "compact record still carries {omitted}: {record}"
        );
    }

    // No `view` argument at all: the pre-existing full presentation.
    let full = plain(&list_call(&p, &[], ""));
    assert!(full.contains("\"isError\":false"), "{full}");
    assert!(full.contains("\"view\":\"full\""), "{full}");
    assert!(full.contains("\"by_status\":{\"running\":1}"), "{full}");
    assert!(full.contains("\"by_health\":{\"ok\":1}"), "{full}");
    assert!(
        full.contains("\"counts_basis\":\"post_refresh_returned\""),
        "{full}"
    );
    let record = record_slice(&full, "runner");
    for kept in [
        "\"task\":\"a long repeated task that compact must not repeat\"",
        "\"dir\":",
        "\"session\":\"mx-runner\"",
        "\"created\":",
        "\"updated\":",
        "\"orchestrator\":",
        "\"socket\":",
        "\"mx_tools\":",
        "\"has_outbox\":true",
        "\"objective\":",
        "\"model\":",
        "\"health\":\"ok\"",
        "\"attention\":\"wait\"",
    ] {
        assert!(record.contains(kept), "full record lacks {kept}: {record}");
    }
    assert!(
        !record.contains("\"health_reason\":"),
        "no health error, no reason: {record}"
    );
    assert!(
        compact.len() < full.len(),
        "compact ({}) must be smaller than full ({})",
        compact.len(),
        full.len()
    );
}

/// Counters describe the filtered set: an objective filter with one
/// settled member counts its done + running, a parent filter counts only
/// that parent's direct children, and neither leaks the others in.
#[test]
fn counters_follow_the_objective_and_parent_filters() {
    let p = Project::new("a1-list-counters");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["objective", "write", "sweep", "Goal: sweep."]);
    assert!(ok, "{err}");
    for name in ["obj-a", "obj-b"] {
        let (ok, _, err) = p.run(&[
            "worker",
            "spawn",
            "--name",
            name,
            "--task",
            "x",
            "--objective",
            "sweep",
        ]);
        assert!(ok, "{err}");
    }
    spawn_one(&p, "loner");
    let (ok, _, err) = p.run(&["worker", "status", "obj-b", "done"]);
    assert!(ok, "{err}");
    outbox_append(&p, "obj-b", "{\"who\":\"obj-b\"}\n");

    let out = plain(&list_call(
        &p,
        &[],
        "\"view\":\"compact\",\"objective\":\"sweep\"",
    ));
    assert!(out.contains("\"isError\":false"), "{out}");
    assert!(out.contains("\"count\":2"), "{out}");
    assert!(
        out.contains("\"by_status\":{\"done\":1,\"running\":1}"),
        "filtered counters: {out}"
    );
    assert!(out.contains("\"by_health\":{\"ok\":2}"), "{out}");
    let done = record_slice(&out, "obj-b");
    assert!(done.contains("\"attention\":\"read_inbox\""), "{done}");
    assert!(done.contains("\"has_outbox\":true"), "{done}");
    let running = record_slice(&out, "obj-a");
    assert!(running.contains("\"attention\":\"wait\""), "{running}");
    assert!(
        out.find("\"name\":\"loner\"").is_none(),
        "the objective filter leaked loner: {out}"
    );

    // Parent filter on the same registry: only the direct child counts.
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "father", "--task", "x"]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run_env(
        &["worker", "spawn", "--name", "kidof", "--task", "x"],
        &[("MX_AGENT", "father")],
    );
    assert!(ok, "{err}");
    let out = plain(&list_call(&p, &[], "\"view\":\"compact\",\"parent\":\"father\""));
    assert!(out.contains("\"count\":1"), "{out}");
    assert!(out.contains("\"by_status\":{\"running\":1}"), "{out}");
    assert!(out.contains("\"name\":\"kidof\""), "{out}");
    assert!(
        out.find("\"name\":\"obj-a\"").is_none(),
        "the parent filter leaked obj-a: {out}"
    );
}

/// The two attention escalations reachable through the fake tmux: a
/// pending-approval worker needs approval, and a worker whose pane tail
/// names a missing model needs a human -- with the diagnosis carried as
/// `health_reason` in both views. A merely running worker stays `wait`.
#[test]
fn pending_and_health_error_attention_in_both_views() {
    let p = Project::new("a1-list-attention");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "needs-approve",
        "--approve",
        "--approve-timeout",
        "600",
        "--task",
        "x",
    ]);
    assert!(ok, "{err}");
    // Keep the fake server state empty of sessions: the pending worker
    // has no pane, so refresh must judge it pending, not exited.
    fs::write(p.dir.join("sessions"), "").unwrap();
    spawn_one(&p, "wedged");

    let old = (epoch_secs() - 900).to_string();
    let tail = "unexpected status 404 Not Found: Provider error 404 \
                {\"error\":{\"message\":\"Model 'deepseek-v4.1-flash-1017' not found\"}} \
                url: http://127.0.0.1:10100/v1/responses";
    let envs: &[(&str, &str)] = &[("MX_FAKE_ACTIVITY", &old), ("MX_FAKE_PANE", tail)];
    let reason = "\"health_reason\":\"model `deepseek-v4.1-flash-1017` \
        does not exist for the provider\"";

    let compact = plain(&list_call(&p, envs, "\"view\":\"compact\""));
    assert!(compact.contains("\"isError\":false"), "{compact}");
    assert!(
        compact.contains("\"by_status\":{\"pending\":1,\"running\":1}"),
        "{compact}"
    );
    assert!(
        compact.contains("\"by_health\":{\"error\":1,\"ok\":1}"),
        "{compact}"
    );
    let pending = record_slice(&compact, "needs-approve");
    assert!(pending.contains("\"status\":\"pending\""), "{pending}");
    assert!(pending.contains("\"attention\":\"approve_needed\""), "{pending}");
    assert!(!pending.contains("\"health_reason\":"), "{pending}");
    let wedged = record_slice(&compact, "wedged");
    assert!(wedged.contains("\"health\":\"error\""), "{wedged}");
    assert!(wedged.contains(reason), "{wedged}");
    assert!(wedged.contains("\"attention\":\"human_needed\""), "{wedged}");
    assert!(!wedged.contains("\"task\":"), "compact wedged: {wedged}");

    let full = plain(&list_call(&p, envs, ""));
    let pending = record_slice(&full, "needs-approve");
    assert!(pending.contains("\"attention\":\"approve_needed\""), "{pending}");
    let wedged = record_slice(&full, "wedged");
    assert!(wedged.contains(reason), "{wedged}");
    assert!(wedged.contains("\"attention\":\"human_needed\""), "{wedged}");
    assert!(wedged.contains("\"task\":"), "full wedged: {wedged}");
}

/// An unknown `view` is a named argument error (never a silent fallback
/// to full), while an explicit `full` and a null `view` both mean the
/// default full presentation.
#[test]
fn unknown_view_is_a_named_error_default_stays_full() {
    let p = Project::new("a1-list-view-arg");
    write_config(&p.dir);
    spawn_one(&p, "plain");

    let out = plain(&list_call(&p, &[], "\"view\":\"bogus\""));
    assert!(out.contains("\"isError\":true"), "{out}");
    assert!(out.contains("invalid argument `view`"), "{out}");
    assert!(out.contains("`bogus`"), "{out}");
    assert!(out.contains("`compact`"), "{out}");

    for arguments in ["\"view\":\"full\"", "\"view\":null"] {
        let out = plain(&list_call(&p, &[], arguments));
        assert!(out.contains("\"isError\":false"), "{out}");
        assert!(out.contains("\"view\":\"full\""), "{out}");
        let record = record_slice(&out, "plain");
        assert!(record.contains("\"task\":"), "{arguments}: {record}");
        assert!(record.contains("\"attention\":\"wait\""), "{record}");
    }
}
