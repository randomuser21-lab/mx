//! A1-2 (bounded to list/read): the additive `next_action` field.
//!
//! `list_workers` gains `next_action {tool,args,reason}` only on hard
//! states -- a `human_needed` record (terminal `read_worker`), a
//! `read_inbox` record with an outbox present (inbox `read_worker`),
//! or an `approve_needed` record (a filtered re-list, because there is
//! no MCP approval tool and human approval stays outside MCP) -- and
//! only when the caller's policy allows the suggested tool. Healthy
//! fleets (running workers, a done worker with no outbox) carry no
//! field at all.
//!
//! `read_worker` with `inbox: true` gains it in `structuredContent`
//! only (the terminal text reply is byte-unchanged) when more complete
//! lines remain after the returned cursor (re-read with
//! `since=<cursor>`), or when the inbox is empty for a `done`/`error`
//! worker (`list_workers` under the record's parent). The real inbox
//! reply carries no `has_more` flag, so the first rule is exercised
//! through the scan cap: more than 4 MiB of unread lines leaves
//! complete lines after the returned cursor.

mod common;

use common::*;
use std::fs;

/// One MCP `list_workers` call with `arguments` as raw JSON object body.
fn list_call(p: &Project, envs: &[(&str, &str)], arguments: &str) -> String {
    let mut request = String::from("{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",");
    request.push_str("\"params\":{\"name\":\"list_workers\",\"arguments\":{");
    request.push_str(arguments);
    request.push_str("}}}\n");
    mcp_call(p, envs, &request)
}

/// One MCP `read_worker` call with `arguments` as raw JSON object body.
fn read_call(p: &Project, envs: &[(&str, &str)], arguments: &str) -> String {
    let mut request = String::from("{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",");
    request.push_str("\"params\":{\"name\":\"read_worker\",\"arguments\":{");
    request.push_str(arguments);
    request.push_str("}}}\n");
    mcp_call(p, envs, &request)
}

/// The raw MCP line holds JSON twice (escaped `text` content and
/// `structuredContent`); unescaping the quotes makes the fields inside
/// both readable with the same substrings.
fn plain(out: &str) -> String {
    out.replace("\\\"", "\"")
}

/// The record object for `name`, from its `"name"` key to its closing
/// brace (fixture values carry no `}` of their own).
fn record_slice<'a>(out: &'a str, name: &str) -> &'a str {
    let start = out
        .find(&format!("\"name\":\"{name}\""))
        .unwrap_or_else(|| panic!("record {name} missing: {out}"));
    let rest = &out[start..];
    let end = rest
        .find('}')
        .unwrap_or_else(|| panic!("record {name} unclosed: {out}"));
    &rest[..=end]
}

fn assert_no_next_action(out: &str) {
    assert!(
        !out.contains("next_action"),
        "unexpected next_action: {out}"
    );
}

/// Spawn a worker whose own MCP policy is exactly `tools`.
fn spawn_with_tools(p: &Project, name: &str, tools: &str) {
    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        name,
        "--task",
        "x",
        "--mx-tools",
        tools,
    ]);
    assert!(ok, "{err}");
}

/// A `human_needed` record (diagnosed pane error) outranks a settled
/// worker with an unread outbox: the single suggestion is the terminal
/// read of the wedged worker, which is where its cause is visible.
#[test]
fn list_human_needed_suggests_terminal_read_over_read_inbox() {
    let p = Project::new("a1-next-human");
    write_config(&p.dir);
    spawn_one(&p, "wedged");
    spawn_one(&p, "finisher");
    let (ok, _, err) = p.run(&["worker", "status", "finisher", "done"]);
    assert!(ok, "{err}");
    outbox_append(&p, "finisher", "{\"who\":\"finisher\"}\n");

    let old = (epoch_secs() - 900).to_string();
    let tail = "unexpected status 404 Not Found: Provider error 404 \
                {\"error\":{\"message\":\"Model 'deepseek-v4.1-flash-1017' not found\"}} \
                url: http://127.0.0.1:10100/v1/responses";
    let envs: &[(&str, &str)] = &[("MX_FAKE_ACTIVITY", &old), ("MX_FAKE_PANE", tail)];

    let out = plain(&list_call(&p, envs, ""));
    assert!(out.contains("\"isError\":false"), "{out}");
    let wedged = record_slice(&out, "wedged");
    assert!(
        wedged.contains("\"attention\":\"human_needed\""),
        "{wedged}"
    );
    assert!(
        wedged.contains("model `deepseek-v4.1-flash-1017` does not exist"),
        "{wedged}"
    );
    let finisher = record_slice(&out, "finisher");
    assert!(
        finisher.contains("\"attention\":\"read_inbox\""),
        "{finisher}"
    );
    assert!(finisher.contains("\"has_outbox\":true"), "{finisher}");

    assert!(
        out.contains(
            "\"next_action\":{\"tool\":\"read_worker\",\"args\":{\"name\":\"wedged\"},\"reason\":\"worker `wedged` needs human attention (attention human_needed)"
        ),
        "{out}"
    );
}

/// A settled worker with an outbox present suggests the inbox read.
#[test]
fn list_read_inbox_present_suggests_inbox_read() {
    let p = Project::new("a1-next-readinbox");
    write_config(&p.dir);
    spawn_one(&p, "finisher");
    let (ok, _, err) = p.run(&["worker", "status", "finisher", "done"]);
    assert!(ok, "{err}");
    outbox_append(&p, "finisher", "{\"who\":\"finisher\"}\n");

    let out = plain(&list_call(&p, &[], ""));
    assert!(out.contains("\"isError\":false"), "{out}");
    let record = record_slice(&out, "finisher");
    assert!(record.contains("\"attention\":\"read_inbox\""), "{record}");
    assert!(record.contains("\"has_outbox\":true"), "{record}");
    assert!(
        out.contains(
            "\"next_action\":{\"tool\":\"read_worker\",\"args\":{\"name\":\"finisher\",\"inbox\":true},\"reason\":\"worker `finisher` is done (attention read_inbox) and has an outbox"
        ),
        "{out}"
    );
}

/// `approve_needed` has no MCP approval tool: the suggestion is a
/// re-list with the caller's own filters preserved, and its reason
/// says human approval is required outside MCP.
#[test]
fn list_approve_needed_suggests_filtered_relist_not_an_approval() {
    let p = Project::new("a1-next-approve");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["objective", "write", "sweep", "Goal: sweep."]);
    assert!(ok, "{err}");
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
        "--objective",
        "sweep",
    ]);
    assert!(ok, "{err}");
    // Keep the fake server state empty of sessions: the pending worker
    // has no pane, so refresh must judge it pending, not exited.
    fs::write(p.dir.join("sessions"), "").unwrap();

    let out = plain(&list_call(&p, &[], "\"objective\":\"sweep\""));
    assert!(out.contains("\"isError\":false"), "{out}");
    let pending = record_slice(&out, "needs-approve");
    assert!(
        pending.contains("\"attention\":\"approve_needed\""),
        "{pending}"
    );
    assert!(
        out.contains(
            "\"next_action\":{\"tool\":\"list_workers\",\"args\":{\"objective\":\"sweep\"},\"reason\":\"worker `needs-approve` is pending approval (approve_needed): human approval is required outside MCP"
        ),
        "{out}"
    );
    assert!(
        out.contains("there is no MCP approval tool"),
        "the reason must not pretend an MCP approval exists: {out}"
    );
    assert!(
        !out.contains("\"next_action\":{\"tool\":\"read_worker\""),
        "approve_needed never suggests a read: {out}"
    );

    // An explicit empty parent filter (the root workers) is preserved
    // as-is in the suggestion.
    let out = plain(&list_call(&p, &[], "\"parent\":\"\""));
    assert!(out.contains("\"isError\":false"), "{out}");
    assert!(
        out.contains("\"next_action\":{\"tool\":\"list_workers\",\"args\":{\"parent\":\"\"}"),
        "{out}"
    );
}

/// A done worker with no outbox file is `read_inbox` by the pure
/// attention rule but has nothing to read: no field.
#[test]
fn list_done_without_outbox_carries_no_next_action() {
    let p = Project::new("a1-next-nooutbox");
    write_config(&p.dir);
    spawn_one(&p, "silent");
    let (ok, _, err) = p.run(&["worker", "status", "silent", "done"]);
    assert!(ok, "{err}");

    let out = plain(&list_call(&p, &[], ""));
    assert!(out.contains("\"isError\":false"), "{out}");
    let record = record_slice(&out, "silent");
    assert!(record.contains("\"attention\":\"read_inbox\""), "{record}");
    assert!(record.contains("\"has_outbox\":false"), "{record}");
    assert_no_next_action(&out);
}

/// A healthy running fleet carries no field (byte-identical reply).
#[test]
fn list_healthy_running_carries_no_next_action() {
    let p = Project::new("a1-next-healthy");
    write_config(&p.dir);
    spawn_one(&p, "runner");
    outbox_append(&p, "runner", "{\"who\":\"runner\"}\n");

    let out = plain(&list_call(&p, &[], ""));
    assert!(out.contains("\"isError\":false"), "{out}");
    let record = record_slice(&out, "runner");
    assert!(record.contains("\"attention\":\"wait\""), "{record}");
    assert_no_next_action(&out);
}

/// MCP is gone, so a `--mx-tools` the spawn still accepts no longer narrows
/// the caller: a done worker with an unread outbox keeps the inbox-read
/// suggestion instead of being filtered out of it, and the record carries no
/// policy at all.
#[test]
fn list_suggests_the_inbox_read_whatever_policy_was_requested() {
    let p = Project::new("a1-next-list-restricted");
    write_config(&p.dir);
    spawn_with_tools(&p, "viewer", "list_workers");
    spawn_one(&p, "finisher");
    let (ok, _, err) = p.run(&["worker", "status", "finisher", "done"]);
    assert!(ok, "{err}");
    outbox_append(&p, "finisher", "{\"who\":\"finisher\"}\n");

    let envs: &[(&str, &str)] = &[("MX_AGENT", "viewer")];
    let out = plain(&list_call(&p, envs, ""));
    assert!(out.contains("\"isError\":false"), "{out}");
    let record = record_slice(&out, "finisher");
    assert!(record.contains("\"attention\":\"read_inbox\""), "{record}");
    assert!(record.contains("\"mx_tools\":null"), "{record}");
    assert!(
        out.contains("\"next_action\":{\"tool\":\"read_worker\""),
        "the suggestion is not filtered by a tool policy any more: {out}"
    );
}

/// An empty inbox for a done worker suggests listing the siblings
/// under the record's parent. The field lives in structuredContent
/// only: it appears exactly once in the raw reply (the terminal text
/// reply is unchanged).
#[test]
fn read_empty_inbox_done_suggests_list_under_parent() {
    let p = Project::new("a1-next-emptydone");
    write_config(&p.dir);
    spawn_one(&p, "father");
    let (ok, _, err) = p.run_env(
        &["worker", "spawn", "--name", "kid", "--task", "x"],
        &[("MX_AGENT", "father")],
    );
    assert!(ok, "{err}");
    let (ok, _, err) = p.run(&["worker", "status", "kid", "done"]);
    assert!(ok, "{err}");

    let raw = read_call(&p, &[], "\"name\":\"kid\",\"inbox\":true");
    assert_eq!(
        raw.matches("next_action").count(),
        1,
        "structuredContent only, terminal text unchanged: {raw}"
    );
    let out = plain(&raw);
    assert!(out.contains("\"isError\":false"), "{out}");
    assert!(out.contains("\"channel\":\"inbox\""), "{out}");
    assert!(out.contains("\"status\":\"done\""), "{out}");
    assert!(out.contains("\"cursor\":null"), "{out}");
    assert!(out.contains("\"lines\":[]"), "{out}");
    assert!(
        out.contains(
            "\"next_action\":{\"tool\":\"list_workers\",\"args\":{\"parent\":\"father\"},\"reason\":\"inbox for worker `kid` is empty while its status is done"
        ),
        "{out}"
    );
}

/// The same for the empty-inbox fallback: no allowlist drops the
/// `list_workers` suggestion any more.
#[test]
fn read_empty_inbox_done_suggests_the_list_whatever_policy_was_requested() {
    let p = Project::new("a1-next-read-restricted");
    write_config(&p.dir);
    // The requested allowlist is accepted and ignored: the reader may
    // spawn (so `kid` lands in its subtree, readable).
    spawn_with_tools(&p, "reader", "read_worker,spawn_worker");
    let (ok, _, err) = p.run_env(
        &["worker", "spawn", "--name", "kid", "--task", "x"],
        &[("MX_AGENT", "reader")],
    );
    assert!(ok, "{err}");
    let (ok, _, err) = p.run(&["worker", "status", "kid", "done"]);
    assert!(ok, "{err}");

    let envs: &[(&str, &str)] = &[("MX_AGENT", "reader")];
    let out = plain(&read_call(&p, envs, "\"name\":\"kid\",\"inbox\":true"));
    assert!(out.contains("\"isError\":false"), "{out}");
    assert!(out.contains("\"lines\":[]"), "{out}");
    assert!(
        out.contains("\"next_action\":{\"tool\":\"list_workers\",\"args\":{\"parent\":\"reader\"}"),
        "the suggestion is not filtered by a tool policy any more: {out}"
    );
}

/// Healthy channel reads carry no field: a non-empty inbox read that
/// reached EOF (done worker, report returned) and an empty inbox for
/// a still-running worker are both normal states, not hard ones.
#[test]
fn read_healthy_inbox_carries_no_next_action() {
    let p = Project::new("a1-next-readhealthy");
    write_config(&p.dir);
    spawn_one(&p, "reporter");
    let (ok, _, err) = p.run(&["worker", "status", "reporter", "done"]);
    assert!(ok, "{err}");
    outbox_append(&p, "reporter", "{\"who\":\"reporter\"}\n");
    spawn_one(&p, "busy");

    let out = plain(&read_call(&p, &[], "\"name\":\"reporter\",\"inbox\":true"));
    assert!(out.contains("\"isError\":false"), "{out}");
    assert!(out.contains("\"who\":\"reporter\""), "{out}");
    assert!(
        !out.contains("\"cursor\":null"),
        "a present outbox returns its end cursor: {out}"
    );
    assert_no_next_action(&out);

    let out = plain(&read_call(&p, &[], "\"name\":\"busy\",\"inbox\":true"));
    assert!(out.contains("\"isError\":false"), "{out}");
    assert!(out.contains("\"status\":\"running\""), "{out}");
    assert!(out.contains("\"lines\":[]"), "{out}");
    assert_no_next_action(&out);
}

/// More complete lines after the returned cursor (`has_more`): the
/// suggestion replays the same call with `since` set to the cursor
/// this very reply returned. Exercised past the scan cap (4 MiB of
/// unread lines), the only way the real scan stops before EOF.
#[test]
fn read_inbox_with_more_lines_suggests_since_cursor() {
    let p = Project::new("a1-next-hasmore");
    write_config(&p.dir);
    spawn_one(&p, "big");
    let pad = "x".repeat(100);
    let mut content = String::new();
    for _ in 0..36_000 {
        content.push_str("{\"who\":\"big\",\"pad\":\"");
        content.push_str(&pad);
        content.push_str("\"}\n");
    }
    let scan_cap = 4 << 20;
    assert!(content.len() > scan_cap, "fixture must pass the scan cap");
    outbox_append(&p, "big", &content);

    let out = plain(&read_call(&p, &[], "\"name\":\"big\",\"inbox\":true"));
    assert!(out.contains("\"isError\":false"), "{out}");
    assert!(out.contains("\"channel\":\"inbox\""), "{out}");
    let marker = "\"cursor\":\"";
    let start = out
        .find(marker)
        .unwrap_or_else(|| panic!("returned cursor missing: {}", &out[..400]));
    let rest = &out[start + marker.len()..];
    let cursor = &rest[..rest
        .find('"')
        .unwrap_or_else(|| panic!("cursor unclosed: {out}"))];
    assert!(!cursor.is_empty(), "{out}");
    assert!(
        out.contains(
            "\"next_action\":{\"tool\":\"read_worker\",\"args\":{\"name\":\"big\",\"inbox\":true,"
        ),
        "{out}"
    );
    assert!(
        out.contains(&format!("\"since\":\"{cursor}\"")),
        "the suggestion must replay from the returned cursor: {out}"
    );
    assert!(out.contains("has_more"), "{out}");
}
