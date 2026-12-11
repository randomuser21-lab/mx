//! A1-5: `wait_workers` returns the structured wait buckets as
//! `structuredContent` on every path -- success, timeout and
//! disappearance alike -- without changing the report text or the T8
//! error codes (timeout / disappeared stay `isError:true`).
//!
//! The buckets are by name (`errors` carries names, not the text's
//! `name (reason)` entries; the reason stays in the text). `complete`
//! is the CLI verdict: true exactly when `mx worker wait` would exit
//! 0 -- finished, idle-settled (still in `pending`) or wedged (still
//! in `errors`) -- so it is `!timed_out && disappeared.is_empty()`,
//! not the prototype's all-buckets-empty rule. A wait that timed out
//! or saw a disappearance also carries a `next_action`
//! (`{tool, args, reason}`) filtered by the caller's policy:
//! `list_workers`, else `read_worker`, else a renewed `wait_workers`
//! for the pending names.

mod common;

use common::*;
use std::io::Write as _;
use std::process::{Child, Command, Stdio};

/// One MCP `wait_workers` call with `arguments` as raw JSON object body.
fn wait_call(p: &Project, envs: &[(&str, &str)], arguments: &str) -> String {
    let mut request = String::from(
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",",
    );
    request.push_str("\"params\":{\"name\":\"wait_workers\",\"arguments\":{");
    request.push_str(arguments);
    request.push_str("}}}\n");
    mcp_call(p, envs, &request)
}

/// Spawn `mx mcp` as a child with stdin still open, so a test can
/// mutate the registry while a blocking `wait_workers` call is in
/// flight (the `commfix-w3-wait` shape).
fn spawn_mcp_child(p: &Project) -> Child {
    let path = format!(
        "{}:{}",
        p.dir.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let mut command = Command::new(mx());
    command
        .args(["mcp", "--root", p.dir.to_str().unwrap()])
        .current_dir(&p.dir)
        .env("PATH", path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    scrub_worker_env(&mut command);
    command.env("MX_STATE_MODE", "local");
    command.env("MX_STATE_HOME", p.dir.join("state-home"));
    command.spawn().unwrap()
}

/// Finished workers: success carrying every bucket, no `next_action`,
/// and the historical report text verbatim.
#[test]
fn finished_wait_carries_structured_buckets_and_no_next_action() {
    let p = Project::new("a1-wait-finished");
    write_config(&p.dir);
    spawn_one(&p, "a15done");
    let (ok, _, err) = p.run(&["worker", "status", "a15done", "done"]);
    assert!(ok, "{err}");
    let out = wait_call(
        &p,
        &[],
        "\"names\":[\"a15done\"],\"timeout_seconds\":5",
    );
    assert!(out.contains("\"isError\":false"), "{out}");
    assert!(
        out.contains(
            "\"structuredContent\":{\"finished\":[\"a15done\"],\"pending\":[],\
             \"errors\":[],\"pending_approval\":[],\"disappeared\":[],\
             \"statuses\":{\"a15done\":\"done\"},\"timed_out\":false,\"complete\":true}"
        ),
        "{out}"
    );
    assert!(!out.contains("\"next_action\""), "{out}");
    assert!(
        out.contains(
            "finished: a15done. pending: none. errors: none. \
             pending_approval: none. statuses: a15done=done"
        ),
        "{out}"
    );
}

/// Timeout: still `isError:true` (T8 unchanged) but the error result
/// now carries the structured buckets too, plus a policy-allowed
/// `next_action`; the text is the same report the CLI prints.
#[test]
fn timed_out_wait_is_error_and_carries_buckets_with_next_action() {
    let p = Project::new("a1-wait-timeout");
    write_config(&p.dir);
    spawn_one(&p, "a15slow");
    let out = wait_call(
        &p,
        &[],
        "\"names\":[\"a15slow\"],\"timeout_seconds\":1",
    );
    assert!(out.contains("\"isError\":true"), "{out}");
    assert!(
        out.contains(
            "\"structuredContent\":{\"finished\":[],\"pending\":[\"a15slow\"],\
             \"errors\":[],\"pending_approval\":[],\"disappeared\":[],\
             \"statuses\":{\"a15slow\":\"running\"},\"timed_out\":true,\"complete\":false"
        ),
        "{out}"
    );
    assert!(
        out.contains(
            "\"next_action\":{\"tool\":\"list_workers\",\"args\":{},\
             \"reason\":\"worker(s) a15slow are still pending at the timeout; \
             call list_workers to see the current workers\"}"
        ),
        "{out}"
    );
    assert!(
        out.contains(
            "finished: none. pending: a15slow. errors: none. \
             pending_approval: none. statuses: a15slow=running"
        ),
        "{out}"
    );
}

/// Idle-settled: a success by the caller's own rule, so `complete`
/// stays true even though the worker is listed in `pending` -- the
/// point where the CLI-coherent definition parts from the prototype's.
#[test]
fn idle_settled_wait_is_complete_success_with_structured_pending() {
    let p = Project::new("a1-wait-idle");
    write_config(&p.dir);
    spawn_one(&p, "a15quiet");
    let old = (epoch_secs() - 600).to_string();
    let out = wait_call(
        &p,
        &[("MX_FAKE_ACTIVITY", &old)],
        "\"names\":[\"a15quiet\"],\"idle_settle\":true,\"timeout_seconds\":30",
    );
    assert!(out.contains("\"isError\":false"), "{out}");
    assert!(
        out.contains(
            "\"structuredContent\":{\"finished\":[],\"pending\":[\"a15quiet\"],\
             \"errors\":[],\"pending_approval\":[],\"disappeared\":[],\
             \"statuses\":{\"a15quiet\":\"running\"},\"timed_out\":false,\"complete\":true}"
        ),
        "{out}"
    );
    assert!(!out.contains("\"next_action\""), "{out}");
    assert!(out.contains("pending: a15quiet"), "{out}");
    assert!(out.contains("a15quiet (idle)=running"), "{out}");
}

/// Wedged pane: settled under `errors:` and still a success
/// (`complete:true`, `isError:false`). The structured `errors`
/// bucket carries the name only; the reason stays in the text.
#[test]
fn wedged_wait_carries_error_names_and_stays_complete() {
    let p = Project::new("a1-wait-wedged");
    write_config(&p.dir);
    spawn_one(&p, "a15wedged");
    let old = (epoch_secs() - 900).to_string();
    let tail = "unexpected status 404 Not Found: Provider error 404 \
                {\"error\":{\"message\":\"Model 'deepseek-v4.1-flash-1017' not found\"}}";
    let out = wait_call(
        &p,
        &[("MX_FAKE_ACTIVITY", &old), ("MX_FAKE_PANE", tail)],
        "\"names\":[\"a15wedged\"],\"timeout_seconds\":10",
    );
    assert!(out.contains("\"isError\":false"), "{out}");
    assert!(
        out.contains("\"errors\":[\"a15wedged\"]"),
        "{out}"
    );
    assert!(
        out.contains("\"statuses\":{\"a15wedged\":\"running\"}"),
        "{out}"
    );
    assert!(
        out.contains("\"timed_out\":false,\"complete\":true"),
        "{out}"
    );
    assert!(!out.contains("\"next_action\""), "{out}");
    assert!(out.contains("errors: a15wedged ("), "{out}");
    assert!(out.contains("deepseek-v4.1-flash-1017"), "{out}");
    assert!(!out.contains("\"finished\":[\"a15wedged\"]"), "{out}");
}

/// Disappeared mid-wait: `isError:true` as before, with the
/// `disappeared` bucket (and empty `statuses`, the worker is gone
/// from the listing) in structuredContent and the historical text.
#[test]
fn disappeared_wait_is_error_with_structured_bucket() {
    let p = Project::new("a1-wait-disappeared");
    write_config(&p.dir);
    spawn_one(&p, "a15gone");
    let mut child = spawn_mcp_child(&p);
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(
            b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":\
              {\"name\":\"wait_workers\",\"arguments\":{\"names\":[\"a15gone\"],\
              \"timeout_seconds\":30}}}\n",
        )
        .unwrap();
    std::thread::sleep(std::time::Duration::from_secs(2));
    let (ok, _, err) = p.run(&["worker", "kill", "a15gone", "--forget"]);
    assert!(ok, "{err}");
    drop(child.stdin.take());
    let output = child.wait_with_output().unwrap();
    let out = String::from_utf8_lossy(&output.stdout).to_string();
    assert!(out.contains("\"isError\":true"), "{out}");
    assert!(
        out.contains(
            "\"structuredContent\":{\"finished\":[],\"pending\":[],\
             \"errors\":[],\"pending_approval\":[],\"disappeared\":[\"a15gone\"],\
             \"statuses\":{},\"timed_out\":false,\"complete\":false"
        ),
        "{out}"
    );
    assert!(
        out.contains(
            "\"next_action\":{\"tool\":\"list_workers\",\"args\":{},\
             \"reason\":\"worker(s) a15gone disappeared during the wait; \
             call list_workers to see the current workers\"}"
        ),
        "{out}"
    );
    assert!(
        out.contains(
            "finished: none. pending: none. errors: none. \
             pending_approval: none. statuses: none"
        ),
        "{out}"
    );
    assert!(out.contains("disappeared: a15gone"), "{out}");
}

/// `next_action` filtered by the caller's policy: a caller without
/// `list_workers` is offered `read_worker` for the pending worker,
/// never a tool its policy denies.
#[test]
fn next_action_falls_back_to_read_worker_under_a_narrower_policy() {
    let p = Project::new("a1-wait-next-read");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "a15watch",
        "--task",
        "x",
        "--mx-tools",
        "wait_workers,read_worker",
    ]);
    assert!(ok, "{err}");
    spawn_one(&p, "a15slow2");
    let out = wait_call(
        &p,
        &[("MX_AGENT", "a15watch")],
        "\"names\":[\"a15slow2\"],\"timeout_seconds\":1",
    );
    assert!(out.contains("\"isError\":true"), "{out}");
    assert!(out.contains("\"pending\":[\"a15slow2\"]"), "{out}");
    assert!(
        out.contains(
            "\"next_action\":{\"tool\":\"read_worker\",\"args\":{\"name\":\"a15slow2\"},\
             \"reason\":\"worker(s) a15slow2 are still pending at the timeout; \
             call read_worker to inspect a15slow2\"}"
        ),
        "{out}"
    );
    assert!(!out.contains("\"tool\":\"list_workers\""), "{out}");
}

/// Last fallback: a caller allowed only `wait_workers` is offered a
/// renewed wait for exactly the still-pending names.
#[test]
fn next_action_falls_back_to_wait_workers_when_only_that_is_allowed() {
    let p = Project::new("a1-wait-next-wait");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "a15onlywait",
        "--task",
        "x",
        "--mx-tools",
        "wait_workers",
    ]);
    assert!(ok, "{err}");
    spawn_one(&p, "a15slow3");
    let out = wait_call(
        &p,
        &[("MX_AGENT", "a15onlywait")],
        "\"names\":[\"a15slow3\"],\"timeout_seconds\":1",
    );
    assert!(out.contains("\"isError\":true"), "{out}");
    assert!(
        out.contains(
            "\"next_action\":{\"tool\":\"wait_workers\",\
             \"args\":{\"names\":[\"a15slow3\"],\"timeout_seconds\":45},\
             \"reason\":\"worker(s) a15slow3 are still pending at the timeout; \
             call wait_workers to keep waiting for the pending workers\"}"
        ),
        "{out}"
    );
    assert!(!out.contains("\"tool\":\"list_workers\""), "{out}");
    assert!(!out.contains("\"tool\":\"read_worker\""), "{out}");
}
