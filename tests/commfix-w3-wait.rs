//! `wait` MCP/CLI parity (T8 / comm07 P2-2 + comm03): a wait that did
//! not complete must not read as a success on either surface.
//!
//! RED on the pre-fix tree, by reading `worker::wait` and its callers:
//! `wait` returned one text report, the MCP `wait_workers` handler
//! returned it as `Ok` (so `isError:false`) even at the deadline with
//! workers still pending, while the CLI printed the same report and
//! exited 1. And a worker killed with `--forget` mid-wait simply
//! vanished from the next listing: `finished: none. pending: none`
//! and a quiet success (or, for an objective/parent scope, a false
//! `no worker matches` error). The CLI also re-derived its exit code
//! by parsing `pending:` out of the report text and comparing elapsed
//! wall time with the timeout.
//!
//! The pins below: MCP timeout and mid-wait disappearance are
//! `isError:true` with the report as the error text; the CLI exits 1
//! for both and prints the report (now naming the disappeared);
//! idle-settled and wedged (`errors:`) waits stay successes on the
//! MCP surface exactly as they are on the CLI; a pending-approval
//! worker at the deadline is a timeout.

mod common;

use common::*;
use std::fs;
use std::io::Write as _;
use std::process::{Child, Command, Stdio};

/// Spawn `mx worker wait` as a child with the same scrubbed
/// environment `Project::run_env` builds, without blocking on it
/// (the shape of `tst02_spawn_wait` in tests/lifecycle.rs, which
/// this crate cannot import).
fn spawn_wait_child(p: &Project, args: &[&str]) -> Child {
    let path = format!(
        "{}:{}",
        p.dir.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let mut command = Command::new(mx());
    command.args(args).current_dir(&p.dir).env("PATH", path);
    scrub_worker_env(&mut command);
    command.env("MX_STATE_MODE", "local");
    command.env("MX_STATE_HOME", p.dir.join("state-home"));
    command.env("HOME", p.dir.join("test-home"));
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

/// Spawn `mx mcp` as a child (the environment `mcp_call` builds)
/// with its stdin still open, so a test can mutate the registry
/// while a blocking `wait_workers` call is in flight.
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

/// The record file of a spawned worker, found by content: the file
/// name is a derived stem, not the worker name. Spawned records
/// are pretty-printed on disk (`"name": "vanish"`).
fn record_file(p: &Project, name: &str) -> std::path::PathBuf {
    fs::read_dir(p.dir.join(".mx/workers"))
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .find(|path| {
            path.extension().and_then(|ext| ext.to_str()) == Some("json")
                && fs::read_to_string(path).is_ok_and(|text| {
                    text.contains(&format!("\"name\": \"{name}\""))
                        || text.contains(&format!("\"name\":\"{name}\""))
                })
        })
        .unwrap_or_else(|| panic!("no record file for {name}"))
}

/// Rewrite one scalar field of a record in place: locate `"field"`,
/// skip the colon and any whitespace, then replace the quoted
/// string or the number that follows.
fn rewrite_record_field(p: &Project, name: &str, field: &str, replacement: &str) {
    let path = record_file(p, name);
    let text = fs::read_to_string(&path).unwrap();
    let needle = format!("\"{field}\"");
    let at = text
        .find(&needle)
        .unwrap_or_else(|| panic!("{field} missing: {text}"));
    let rest = &text[at + needle.len()..];
    let colon = rest.find(':').expect("field without colon");
    let value_at = at + needle.len() + colon + 1;
    let tail = text[value_at..].trim_start();
    let skip = text[value_at..].len() - tail.len();
    let value_at = value_at + skip;
    let end = if let Some(after_quote) = tail.strip_prefix('"') {
        after_quote.find('"').expect("unterminated string field") + 2
    } else {
        tail.find(|c: char| !c.is_ascii_digit())
            .unwrap_or(tail.len())
    };
    let mut rewritten = text[..value_at].to_string();
    rewritten.push_str(replacement);
    rewritten.push_str(&text[value_at + end..]);
    fs::write(&path, rewritten).unwrap();
}

/// A timed-out MCP wait is `isError:true` carrying the report, at
/// parity with the CLI exiting 1 over the same report.
#[test]
fn mcp_wait_timeout_is_an_error_not_a_quiet_success() {
    let p = Project::new("w3-wait-mcp-timeout");
    write_config(&p.dir);
    spawn_one(&p, "slowmcp");
    let request = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":\
                   {\"name\":\"wait_workers\",\"arguments\":{\"names\":[\"slowmcp\"],\
                   \"timeout_seconds\":1}}}\n";
    let out = mcp_call(&p, &[], request);
    assert!(
        out.contains("\"isError\":true"),
        "a timed-out wait must be isError:true: {out}"
    );
    assert!(out.contains("pending: slowmcp"), "{out}");
    assert!(out.contains("slowmcp=running"), "{out}");
}

/// The finished half of the parity pair: a wait whose workers
/// actually finished stays `isError:false` on MCP.
#[test]
fn mcp_wait_finished_is_still_a_success() {
    let p = Project::new("w3-wait-mcp-finished");
    write_config(&p.dir);
    spawn_one(&p, "donemcp");
    let (ok, _, err) = p.run(&["worker", "status", "donemcp", "done"]);
    assert!(ok, "{err}");
    let request = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":\
                   {\"name\":\"wait_workers\",\"arguments\":{\"names\":[\"donemcp\"],\
                   \"timeout_seconds\":5}}}\n";
    let out = mcp_call(&p, &[], request);
    assert!(out.contains("\"isError\":false"), "{out}");
    assert!(out.contains("finished: donemcp"), "{out}");
}

/// A pending-approval worker at the deadline is unfinished work:
/// the CLI exits 1 over its `pending_approval:` section, so the MCP
/// surface must answer `isError:true` with that report, not a
/// quiet success.
#[test]
fn mcp_wait_pending_approval_at_the_deadline_is_a_timeout() {
    let p = Project::new("w3-wait-mcp-pending");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "approvalmcp",
        "--approve",
        "--task",
        "x",
    ]);
    assert!(ok, "{err}");
    // Empty fake-server state file, as in the lifecycle pending
    // tests: the wait loop must reach the pending logic, not a
    // fake transport error.
    fs::write(p.dir.join("sessions"), "").unwrap();
    let request = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":\
                   {\"name\":\"wait_workers\",\"arguments\":{\"names\":[\"approvalmcp\"],\
                   \"timeout_seconds\":2}}}\n";
    let out = mcp_call(&p, &[], request);
    assert!(
        out.contains("\"isError\":true"),
        "pending_approval at the deadline must be isError:true: {out}"
    );
    assert!(out.contains("pending_approval: approvalmcp"), "{out}");
}

/// Idle parity: an `--idle`-settled (here `idle_settle:true`) wait
/// ends early with the worker still in `pending:` — the caller's
/// own completion rule — and stays a success on MCP exactly as
/// the CLI exits 0 for the same report.
#[test]
fn mcp_wait_idle_settle_is_still_a_success() {
    let p = Project::new("w3-wait-mcp-idle");
    write_config(&p.dir);
    spawn_one(&p, "quietmcp");
    let old = (epoch_secs() - 600).to_string();
    let request = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":\
                   {\"name\":\"wait_workers\",\"arguments\":{\"names\":[\"quietmcp\"],\
                   \"idle_settle\":true,\"timeout_seconds\":30}}}\n";
    let out = mcp_call(&p, &[("MX_FAKE_ACTIVITY", &old)], request);
    assert!(
        out.contains("\"isError\":false"),
        "an idle-settled wait is a success the caller opted into: {out}"
    );
    assert!(out.contains("quietmcp (idle)=running"), "{out}");
    assert!(out.contains("pending: quietmcp"), "{out}");
    assert!(out.contains("finished: none"), "{out}");
}

/// Wedged parity: a harness whose pane tail names a cause settles
/// the wait under `errors:` with the worker still `running`. That
/// early end is a success on the CLI (exit 0, pinned in
/// tests/team.rs); MCP must not reclassify it as an error.
#[test]
fn mcp_wait_settles_on_a_wedged_worker_as_a_success() {
    let p = Project::new("w3-wait-mcp-wedged");
    write_config(&p.dir);
    spawn_one(&p, "wedgedmcp");
    let old = (epoch_secs() - 900).to_string();
    let tail = "unexpected status 404 Not Found: Provider error 404 \
                {\"error\":{\"message\":\"Model 'deepseek-v4.1-flash-1017' not found\"}}";
    let request = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":\
                   {\"name\":\"wait_workers\",\"arguments\":{\"names\":[\"wedgedmcp\"],\
                   \"timeout_seconds\":10}}}\n";
    let out = mcp_call(
        &p,
        &[("MX_FAKE_ACTIVITY", &old), ("MX_FAKE_PANE", tail)],
        request,
    );
    assert!(
        out.contains("\"isError\":false"),
        "a wedged worker settles the wait as a success: {out}"
    );
    assert!(out.contains("errors: wedgedmcp ("), "{out}");
    assert!(out.contains("deepseek-v4.1-flash-1017"), "{out}");
    assert!(!out.contains("finished: wedgedmcp"), "{out}");
}

/// A worker killed with `--forget` mid-wait is gone from the next
/// listing. The CLI must say so in the report and exit 1, instead
/// of `finished: none. pending: none` at exit 0.
#[test]
fn cli_wait_reports_a_worker_that_disappears_mid_wait() {
    let p = Project::new("w3-wait-cli-vanish");
    write_config(&p.dir);
    spawn_one(&p, "vanish");
    let mut child = spawn_wait_child(&p, &["worker", "wait", "vanish", "--timeout", "30"]);
    // Several ticks in: the wait has seen the worker and is
    // blocked on it (a named wait never idle-settles).
    std::thread::sleep(std::time::Duration::from_secs(2));
    assert!(
        child.try_wait().unwrap().is_none(),
        "wait returned before its worker disappeared"
    );
    let (ok, _, err) = p.run(&["worker", "kill", "vanish", "--forget"]);
    assert!(ok, "{err}");
    let collecting = std::time::Instant::now();
    let output = child.wait_with_output().unwrap();
    let collected = collecting.elapsed();
    let out = String::from_utf8_lossy(&output.stdout).to_string();
    let err_out = String::from_utf8_lossy(&output.stderr).to_string();
    assert!(
        !output.status.success(),
        "a disappeared worker must not read as a successful wait: {out} {err_out}"
    );
    assert!(
        out.contains("disappeared: vanish"),
        "the report must name the disappeared worker: {out} {err_out}"
    );
    assert!(
        collected < std::time::Duration::from_secs(20),
        "wait did not end promptly on the disappearance: {out}"
    );
}

/// The MCP half of the disappearance pin: same mid-wait
/// `--forget`, answered as `isError:true` with the disappeared
/// worker named in the report text.
#[test]
fn mcp_wait_reports_a_worker_that_disappears_mid_wait() {
    let p = Project::new("w3-wait-mcp-vanish");
    write_config(&p.dir);
    spawn_one(&p, "vanishmcp");
    let mut child = spawn_mcp_child(&p);
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(
            b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":\
              {\"name\":\"wait_workers\",\"arguments\":{\"names\":[\"vanishmcp\"],\
              \"timeout_seconds\":30}}}\n",
        )
        .unwrap();
    std::thread::sleep(std::time::Duration::from_secs(2));
    let (ok, _, err) = p.run(&["worker", "kill", "vanishmcp", "--forget"]);
    assert!(ok, "{err}");
    drop(child.stdin.take());
    let output = child.wait_with_output().unwrap();
    let out = String::from_utf8_lossy(&output.stdout).to_string();
    assert!(
        out.contains("\"isError\":true"),
        "a disappeared worker must be isError:true: {out}"
    );
    assert!(
        out.contains("disappeared: vanishmcp"),
        "the report must name the disappeared worker: {out}"
    );
}

/// A same-name respawn mid-wait replaces the incarnation the wait
/// saw (`created` changes; the session name does not). The
/// original worker's outcome is lost even though the name is
/// still there and finishes: the wait must report the
/// disappearance and exit 1, never a quiet success for the new
/// incarnation.
#[test]
fn cli_wait_reports_a_respawned_same_name_worker_as_disappeared() {
    let p = Project::new("w3-wait-cli-respawn");
    write_config(&p.dir);
    spawn_one(&p, "phoenix");
    let mut child = spawn_wait_child(&p, &["worker", "wait", "phoenix", "--timeout", "30"]);
    std::thread::sleep(std::time::Duration::from_secs(2));
    assert!(
        child.try_wait().unwrap().is_none(),
        "wait returned before the respawn"
    );
    let path = record_file(&p, "phoenix");
    let text = fs::read_to_string(&path).unwrap();
    let created_at = text.find("\"created\"").expect("created field");
    let digits_at = text[created_at..]
        .find(|c: char| c.is_ascii_digit())
        .map(|offset| created_at + offset)
        .expect("created value");
    let created_end = text[digits_at..]
        .find(|c: char| !c.is_ascii_digit())
        .map_or(text.len(), |offset| digits_at + offset);
    let created: u64 = text[digits_at..created_end].parse().unwrap();
    let mut rewritten = text[..digits_at].to_string();
    rewritten.push_str(&(created + 100_000).to_string());
    rewritten.push_str(&text[created_end..]);
    fs::write(&path, rewritten).unwrap();
    // Let several ticks see the new incarnation still running:
    // the wait stays blocked (the new worker is watched), and its
    // `(created, session)` no longer matches the incarnation first
    // seen, which the final report reads as disappeared.
    std::thread::sleep(std::time::Duration::from_secs(3));
    assert!(
        child.try_wait().unwrap().is_none(),
        "wait returned over the still-running respawned worker"
    );
    let (ok, _, err) = p.run(&["worker", "status", "phoenix", "done"]);
    assert!(ok, "{err}");
    let output = child.wait_with_output().unwrap();
    let out = String::from_utf8_lossy(&output.stdout).to_string();
    let err_out = String::from_utf8_lossy(&output.stderr).to_string();
    assert!(
        !output.status.success(),
        "a respawned-away worker must not read as a successful wait: {out} {err_out}"
    );
    assert!(
        out.contains("disappeared: phoenix"),
        "the report must name the disappeared incarnation: {out} {err_out}"
    );
    assert!(out.contains("finished: phoenix"), "{out} {err_out}");
}

/// Scoped half of comm03: an objective-scoped worker that matched
/// and then disappears must be reported as disappeared, not
/// collapsed into the false `no worker matches` error a scope
/// that never matched gets (that error is unchanged and pinned
/// in tests/team.rs).
#[test]
fn cli_scoped_wait_reports_a_disappeared_worker_not_no_match() {
    let p = Project::new("w3-wait-cli-scoped-vanish");
    write_config(&p.dir);
    spawn_one(&p, "scopedgone");
    rewrite_record_field(&p, "scopedgone", "objective", "\"goneobj\"");
    let mut child = spawn_wait_child(
        &p,
        &[
            "worker",
            "wait",
            "--objective",
            "goneobj",
            "--timeout",
            "30",
        ],
    );
    std::thread::sleep(std::time::Duration::from_secs(2));
    assert!(
        child.try_wait().unwrap().is_none(),
        "scoped wait returned before its worker disappeared"
    );
    let (ok, _, err) = p.run(&["worker", "kill", "scopedgone", "--forget"]);
    assert!(ok, "{err}");
    let output = child.wait_with_output().unwrap();
    let out = String::from_utf8_lossy(&output.stdout).to_string();
    let err_out = String::from_utf8_lossy(&output.stderr).to_string();
    assert!(
        !output.status.success(),
        "a disappeared scoped worker must exit non-zero: {out} {err_out}"
    );
    assert!(
        out.contains("disappeared: scopedgone"),
        "the report must name the disappeared worker: {out} {err_out}"
    );
    assert!(
        !err_out.contains("no worker matches"),
        "a matched-then-disappeared scope is not an empty scope: {err_out}"
    );
}
