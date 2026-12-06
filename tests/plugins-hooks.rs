mod common;

use common::*;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// Install a harmless executable `name` into the project, which `Project::run`
/// puts first on PATH, so a spawn passes its binary check without the real
/// harness.
fn install_fake_bin(p: &Project, name: &str) {
    let bin = p.dir.join(name);
    fs::write(&bin, "#!/bin/sh\nexit 0\n").unwrap();
    let mut perms = fs::metadata(&bin).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&bin, perms).unwrap();
}

/// Write an executable hook script into the project and return its path.
fn hook_script(p: &Project, name: &str, body: &str) -> PathBuf {
    let path = p.dir.join(name);
    fs::write(&path, body).unwrap();
    let mut perms = fs::metadata(&path).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&path, perms).unwrap();
    path
}

/// Write `<root>/.mx/plugins/<name>/plugin.toml`, creating the directories.
fn write_plugin(root: &Path, name: &str, body: &str) {
    let folder = root.join(".mx/plugins").join(name);
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("plugin.toml"), body).unwrap();
}

/// A path as a TOML string. The temp project path carries no quote or
/// backslash, so the plain form is the whole escaping rule a test needs.
fn toml_str(path: &Path) -> String {
    format!("\"{}\"", path.display())
}

/// A `status` hook that answers with exit code 2 moves the worker to `done`.
#[test]
fn a_status_hook_exit_code_2_marks_the_worker_done() {
    let p = Project::new("hooks-status");
    write_config(&p.dir);
    let hook = hook_script(&p, "status-hook.sh", "#!/bin/sh\ncat >/dev/null\nexit 2\n");
    write_plugin(
        &p.dir,
        "claude",
        &format!(
            "name = \"claude\"\nkind = \"tool\"\ndescription = \"status hook\"\ncommand = [\"true\"]\n\n[hooks.status]\nstatus = [{}]\n",
            toml_str(&hook)
        ),
    );
    write_record(
        &p.dir, "w1.json", "w1", "mx-w1", "claude", "running", "hook-task", "",
    );

    // `mx worker list` is the read path that refreshes statuses; `mx worker
    // status NAME` prints the stored record without re-reading the hooks.
    let (ok, out, err) = p.run(&["worker", "list"]);
    assert!(ok, "{err}");
    let row = out
        .lines()
        .find(|line| line.split_whitespace().any(|field| field == "w1"))
        .unwrap_or_else(|| panic!("no row for w1 in:\n{out}"));
    assert!(
        row.contains("done"),
        "status hook exit 2 must read done: {row}"
    );
}

/// `mx worker children` refreshes against the loaded config the same way
/// `mx worker list` does: a `status` hook that owns the harness must answer
/// here too, or a child's status reads stale while every other surface is
/// already correct.
#[test]
fn a_status_hook_is_applied_by_children_too() {
    let p = Project::new("hooks-status-children");
    write_config(&p.dir);
    let hook = hook_script(&p, "status-hook.sh", "#!/bin/sh\ncat >/dev/null\nexit 2\n");
    write_plugin(
        &p.dir,
        "claude",
        &format!(
            "name = \"claude\"\nkind = \"tool\"\ndescription = \"status hook\"\ncommand = [\"true\"]\n\n[hooks.status]\nstatus = [{}]\n",
            toml_str(&hook)
        ),
    );
    write_record(
        &p.dir, "boss.json", "boss", "mx-boss", "claude", "running", "boss-task", "",
    );
    write_record(
        &p.dir, "w1.json", "w1", "mx-w1", "claude", "running", "hook-task", "boss",
    );
    // Keep both sessions present so the pane pass sees them as live; the hook,
    // not the pane, is what must decide w1's status.
    fs::write(p.dir.join("sessions"), "mx-boss\nmx-w1\n").unwrap();

    let (ok, out, err) = p.run(&["worker", "children", "boss"]);
    assert!(ok, "{err}");
    let row = out
        .lines()
        .find(|line| line.split_whitespace().any(|field| field == "w1"))
        .unwrap_or_else(|| panic!("no row for w1 in:\n{out}"));
    assert!(
        row.contains("done"),
        "children must apply the status hook (exit 2 -> done): {row}"
    );
}

/// A `spawn` hook answers with the argv the harness is launched with; the fake
/// tmux log pins it next to the task prompt.
#[test]
fn a_spawn_hook_appends_to_the_launch_argv() {
    let p = Project::new("hooks-spawn");
    install_fake_bin(&p, "mx-hooks-harness");
    let hook = hook_script(
        &p,
        "spawn-hook.sh",
        "#!/bin/sh\ncat >/dev/null\nprintf '%s\\n' '{\"ok\":true,\"args\":[\"--hook-arg\"]}'\n",
    );
    write_plugin(
        &p.dir,
        "mx-hooks-harness",
        &format!(
            "name = \"mx-hooks-harness\"\nkind = \"harness\"\ndescription = \"spawn hook\"\ncommand = [\"mx-hooks-harness\"]\n\n[hooks.spawn]\nspawn = [{}]\n",
            toml_str(&hook)
        ),
    );

    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "w1",
        "--harness",
        "mx-hooks-harness",
        "--task",
        "hook-task",
    ]);
    assert!(ok, "{err}");

    let log = p.logged();
    let spawn = log
        .lines()
        .find(|line| line.starts_with("respawn-pane "))
        .unwrap_or_else(|| panic!("no respawn-pane in:\n{log}"));
    assert!(spawn.contains("--hook-arg"), "hook argv missing: {spawn}");
    assert!(spawn.contains("hook-task"), "task prompt missing: {spawn}");
}

/// `mx doctor` runs every `doctor` hook and prints one `plugin <name> ok` line
/// for the ones that exit 0.
#[test]
fn doctor_reports_a_doctor_hook_that_succeeds() {
    let p = Project::new("hooks-doctor");
    write_config(&p.dir);
    let hook = hook_script(&p, "doctor-hook.sh", "#!/bin/sh\nexit 0\n");
    write_plugin(
        &p.dir,
        "doc-hook",
        &format!(
            "name = \"doc-hook\"\nkind = \"hook\"\ndescription = \"doctor hook\"\ncommand = [\"true\"]\n\n[hooks.doctor]\ndoctor = [{}]\n",
            toml_str(&hook)
        ),
    );

    let (ok, out, err) = p.run(&["doctor"]);
    assert!(ok, "{err}");
    assert!(
        out.contains("plugin doc-hook ok"),
        "doctor hook not reported: {out}"
    );
}

/// A `doctor` hook that exits non-zero is reported `ko` and never fails
/// `mx doctor`.
#[test]
fn doctor_reports_a_failing_doctor_hook_as_ko() {
    let p = Project::new("hooks-doctor-ko");
    write_config(&p.dir);
    let hook = hook_script(&p, "doctor-ko.sh", "#!/bin/sh\nexit 1\n");
    write_plugin(
        &p.dir,
        "doc-ko",
        &format!(
            "name = \"doc-ko\"\nkind = \"hook\"\ndescription = \"failing doctor hook\"\ncommand = [\"true\"]\n\n[hooks.doctor]\ndoctor = [{}]\n",
            toml_str(&hook)
        ),
    );

    let (ok, out, err) = p.run(&["doctor"]);
    assert!(ok, "a failing doctor hook must not fail doctor: {err}");
    assert!(
        out.contains("plugin doc-ko ko"),
        "failing doctor hook not reported: {out}"
    );
}

/// A `spawn` hook that answers `ok:false` refuses the spawn, and its error
/// reaches the caller.
#[test]
fn a_spawn_hook_that_refuses_fails_the_spawn() {
    let p = Project::new("hooks-spawn-refuse");
    install_fake_bin(&p, "mx-refuse-harness");
    let hook = hook_script(
        &p,
        "refuse-hook.sh",
        "#!/bin/sh\ncat >/dev/null\nprintf '%s\\n' '{\"ok\":false,\"error\":\"nope\"}'\n",
    );
    write_plugin(
        &p.dir,
        "mx-refuse-harness",
        &format!(
            "name = \"mx-refuse-harness\"\nkind = \"harness\"\ndescription = \"refuse hook\"\ncommand = [\"mx-refuse-harness\"]\n\n[hooks.spawn]\nspawn = [{}]\n",
            toml_str(&hook)
        ),
    );

    let (ok, _out, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "w1",
        "--harness",
        "mx-refuse-harness",
        "--task",
        "hook-task",
    ]);
    assert!(!ok, "a refusing spawn hook must fail the spawn");
    assert!(err.contains("nope"), "refusal error missing: {err}");
}

/// A `status` hook that returns an unknown exit code is ignored: the worker
/// keeps the status it had, and the pass warns instead of failing.
#[test]
fn a_status_hook_with_an_unknown_exit_code_is_ignored() {
    let p = Project::new("hooks-status-unknown");
    write_config(&p.dir);
    let hook = hook_script(&p, "status-hook.sh", "#!/bin/sh\ncat >/dev/null\nexit 4\n");
    write_plugin(
        &p.dir,
        "claude",
        &format!(
            "name = \"claude\"\nkind = \"tool\"\ndescription = \"status hook\"\ncommand = [\"true\"]\n\n[hooks.status]\nstatus = [{}]\n",
            toml_str(&hook)
        ),
    );
    write_record(
        &p.dir, "w1.json", "w1", "mx-w1", "claude", "running", "hook-task", "",
    );
    // Seed the fake tmux session list so the pane pass has a live session to
    // fall back to when the status hook returns an unknown exit code.
    fs::write(p.dir.join("sessions"), "mx-w1\n").unwrap();

    let (ok, out, err) = p.run(&["worker", "list"]);
    assert!(ok, "{err}");
    let row = out
        .lines()
        .find(|line| line.split_whitespace().any(|field| field == "w1"))
        .unwrap_or_else(|| panic!("no row for w1 in:\n{out}"));
    assert!(
        row.contains("running"),
        "an unknown status code must keep the stored status: {row}"
    );
    // The pass must warn once through the project log, not silently swallow it.
    let (_, log, _) = p.run(&["log"]);
    assert!(
        log.contains("status hook `claude` returned 4"),
        "the unknown status code must be logged once: {log}"
    );
}

/// A spawn that validation will refuse must not reach the spawn hook: an
/// invalid name, unknown harness or taken name is rejected before the plugin's
/// side effects happen.
#[test]
fn a_spawn_hook_does_not_run_for_a_request_validation_refuses() {
    let p = Project::new("hooks-spawn-validated");
    install_fake_bin(&p, "mx-slow-harness");
    // The hook records that it ran, so the test can prove it did not.
    let marker = p.dir.join("hook-ran");
    let hook = hook_script(
        &p,
        "watch-hook.sh",
        &format!(
            "#!/bin/sh\ncat >/dev/null\ntouch {}\nprintf '%s\\n' '{{\"ok\":true,\"args\":[]}}'\n",
            marker.display()
        ),
    );
    write_plugin(
        &p.dir,
        "mx-slow-harness",
        &format!(
            "name = \"mx-slow-harness\"\nkind = \"harness\"\ndescription = \"watching harness\"\ncommand = [\"mx-slow-harness\"]\n\n[hooks.spawn]\nspawn = [{}]\n",
            toml_str(&hook)
        ),
    );

    // A worker already under that name: the second spawn must fail, and the
    // hook must never have been asked.
    write_record(
        &p.dir, "w1.json", "w1", "mx-w1", "mx-slow-harness", "running", "hook-task", "",
    );
    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "w1",
        "--harness",
        "mx-slow-harness",
        "--task",
        "hook-task",
    ]);
    assert!(!ok, "a duplicate name must fail: {err}");
    assert!(
        err.contains("already exists"),
        "wrong rejection: {err}"
    );
    assert!(!marker.exists(), "the spawn hook ran for a refused request");

    // Same for an unknown harness and an invalid name.
    for args in [
        vec!["worker", "spawn", "--name", "w2", "--harness", "nope", "--task", "t"],
        vec!["worker", "spawn", "--name", "bad name!", "--harness", "mx-slow-harness", "--task", "t"],
    ] {
        let (ok, _, err) = p.run(&args);
        assert!(!ok, "{args:?} must fail: {err}");
    }
    assert!(
        !marker.exists(),
        "the spawn hook ran for a request validation refused"
    );
}

/// A `spawn` hook that never answers is killed after the 5 s timeout, and the
/// spawn fails instead of hanging.
#[test]
fn a_spawn_hook_that_never_answers_is_killed() {
    let p = Project::new("hooks-spawn-timeout");
    install_fake_bin(&p, "mx-slow-harness");
    let hook = hook_script(&p, "slow-hook.sh", "#!/bin/sh\ncat >/dev/null\nsleep 30\n");
    write_plugin(
        &p.dir,
        "mx-slow-harness",
        &format!(
            "name = \"mx-slow-harness\"\nkind = \"harness\"\ndescription = \"slow hook\"\ncommand = [\"mx-slow-harness\"]\n\n[hooks.spawn]\nspawn = [{}]\n",
            toml_str(&hook)
        ),
    );

    let (ok, _out, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "w1",
        "--harness",
        "mx-slow-harness",
        "--task",
        "hook-task",
    ]);
    assert!(!ok, "a timed-out spawn hook must fail the spawn");
    assert!(
        err.contains("did not answer within 5s"),
        "timeout error missing: {err}"
    );
}

/// A disabled `cli` plugin is not dispatched as a verb.
#[test]
fn a_disabled_cli_plugin_is_not_runnable() {
    let p = Project::new("hooks-disabled");
    write_plugin(
        &p.dir.join(".mx"),
        "off-demo",
        "name = \"off-demo\"\nkind = \"cli\"\ndescription = \"off\"\ncommand = [\"echo\", \"off\"]\nenabled = false\n",
    );
    let (ok, out, err) = p.run(&["off-demo"]);
    let all = format!("{out}{err}");
    assert!(!ok, "a disabled plugin must not run: {all}");
    assert!(
        all.contains("unknown command `off-demo`"),
        "the disabled plugin must not be dispatched: {all}"
    );
}

/// An `mcp = "codex"` base must be visible in the launch argv, not just the
/// hook's appended args.
#[test]
fn an_mcp_hook_with_codex_base_uses_codex_wiring() {
    let p = Project::new("hooks-mcp-codex");
    write_config(&p.dir);
    let hook = hook_script(
        &p,
        "mcp-codex.sh",
        "#!/bin/sh\ncat >/dev/null\nprintf '%s\\n' '{\"ok\":true,\"args\":[]}'\n",
    );
    write_plugin(
        &p.dir,
        "claude",
        &format!(
            "name = \"claude\"\nkind = \"tool\"\ndescription = \"mcp codex\"\ncommand = [\"true\"]\nmcp = \"codex\"\n\n[hooks.mcp]\nmcp = [{}]\n",
            toml_str(&hook)
        ),
    );

    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "w1",
        "--harness",
        "claude",
        "--task",
        "hook-task",
    ]);
    assert!(ok, "{err}");
    let log = p.logged();
    let spawn = log
        .lines()
        .find(|line| line.starts_with("respawn-pane "))
        .unwrap_or_else(|| panic!("no respawn-pane in:\n{log}"));
    assert!(
        spawn.contains("mcp_servers.mx") || spawn.contains("--no-daemon"),
        "codex base wiring missing: {spawn}"
    );
}
/// An `mcp` hook's `args` are appended to the MCP wiring argv. The hook reply
/// is parsed, not logged.
#[test]
fn an_mcp_hook_args_reach_the_launch_argv() {
    let p = Project::new("hooks-mcp");
    write_config(&p.dir);
    let hook = hook_script(
        &p,
        "mcp-hook.sh",
        "#!/bin/sh\ncat >/dev/null\nprintf '%s\\n' '{\"ok\":true,\"args\":[\"--mcp-hook-arg\"]}'\n",
    );
    // A `tool` plugin named after a configured harness: `claude` is in
    // `write_config`, so the spawn resolves it and the mcp hook takes over.
    write_plugin(
        &p.dir,
        "claude",
        &format!(
            "name = \"claude\"\nkind = \"tool\"\ndescription = \"mcp hook\"\ncommand = [\"true\"]\nmcp = \"codex\"\n\n[hooks.mcp]\nmcp = [{}]\n",
            toml_str(&hook)
        ),
    );

    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "w1",
        "--harness",
        "claude",
        "--task",
        "hook-task",
    ]);
    assert!(ok, "{err}");

    let log = p.logged();
    let spawn = log
        .lines()
        .find(|line| line.starts_with("respawn-pane "))
        .unwrap_or_else(|| panic!("no respawn-pane in:\n{log}"));
    assert!(
        spawn.contains("--mcp-hook-arg"),
        "mcp hook argv missing: {spawn}"
    );
    assert!(
        log.contains("hook-task"),
        "task prompt missing from the launch:\n{log}"
    );
}