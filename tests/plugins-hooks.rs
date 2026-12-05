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

/// A `spawn` hook answers with the argv the harness is launched with; the fake
/// tmux log pins it next to the task prompt.
#[test]
fn a_spawn_hook_replaces_the_launch_argv() {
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