mod common;

use common::*;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

/// A harmless executable on PATH (the temp project is prepended to PATH), so a
/// spawn succeeds without the real agent and the binary-existence check passes.
const FAKE_BIN: &str = "mx-plugin-harness";

/// Install the fake harness binary into the project, which `Project::run` puts
/// first on PATH.
fn install_fake_bin(p: &Project) {
    let bin = p.dir.join(FAKE_BIN);
    fs::write(&bin, "#!/bin/sh\nexit 0\n").unwrap();
    let mut perms = fs::metadata(&bin).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&bin, perms).unwrap();
}

/// Write `<root>/.mx/plugins/<name>/plugin.toml` with a flat harness manifest:
/// the folder name is the plugin name (the contract requires them to match),
/// and `command` is the argv the harness launches with.
fn write_harness_plugin(root: &Path, name: &str, description: &str, command: &str) {
    let folder = root.join(".mx/plugins").join(name);
    fs::create_dir_all(&folder).unwrap();
    fs::write(
        folder.join("plugin.toml"),
        format!(
            "name = \"{name}\"\nkind = \"harness\"\ndescription = \"{description}\"\ncommand = [\"{command}\", \"--plugin-arg\"]\n"
        ),
    )
    .unwrap();
}

/// The harness row `mx config` prints for one harness, so a test can assert on
/// that line alone.
fn config_line<'a>(out: &'a str, name: &str) -> &'a str {
    out.lines()
        .find(|line| line.split_whitespace().any(|field| field == name))
        .unwrap_or_else(|| panic!("no line for {name} in:\n{out}"))
}

#[test]
fn a_plugin_harness_spawns_through_the_fake_tmux() {
    let p = Project::new("plugin-harness-spawn");
    install_fake_bin(&p);
    write_harness_plugin(&p.dir, "plug", "a plugin harness", FAKE_BIN);

    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "w1", "--harness", "plug", "--task", "plug-task-42"]);
    assert!(ok, "{err}");

    let log = p.logged();
    let spawn = log
        .lines()
        .find(|line| line.starts_with("respawn-pane "))
        .unwrap_or_else(|| panic!("no respawn-pane in:\n{log}"));
    // The plugin argv is pinned: the command, then its args, then the prompt.
    assert!(spawn.contains(FAKE_BIN), "command: {spawn}");
    assert!(spawn.contains("--plugin-arg"), "plugin arg: {spawn}");
    assert!(spawn.contains("plug-task-42"), "task prompt: {spawn}");
}

#[test]
fn models_accepts_a_plugin_harness() {
    let p = Project::new("plugin-harness-models");
    write_harness_plugin(&p.dir, "plug", "a plugin harness", FAKE_BIN);

    let (ok, out, err) = p.run(&["models", "plug"]);
    assert!(ok, "{err}");
    // No models configured: the command names the harness and points at the
    // `[harnesses.NAME]` table, which is where a plugin harness lands.
    assert!(out.contains("plug"), "models should name the plugin:\n{out}");
}

/// `doctor` reports a plugin harness by the command the plugin declares, not by
/// the built-in it happens to wrap: the fake binary is installed so the row is
/// not a "missing command" failure, and the assertion is on the plugin's own
/// argv (`mx-plugin-omp`), which only the plugin path produces.
#[test]
fn doctor_reports_a_plugin_harness() {
    let p = Project::new("plugin-harness-doctor");
    install_fake_bin(&p);
    // A plugin named `omp` (a built-in) whose command is the plugin's own: the
    // row must name that command, proving the plugin wiring was read.
    write_harness_plugin(&p.dir, "omp", "an omp override", "mx-plugin-omp");
    fs::write(p.dir.join("mx-plugin-omp"), "#!/bin/sh\nexit 0\n").unwrap();
    let mut perms = fs::metadata(p.dir.join("mx-plugin-omp")).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(p.dir.join("mx-plugin-omp"), perms).unwrap();

    // `doctor` re-logs the plugin override warning on stderr, so the process
    // exit is non-zero; the assertion is on the harness row itself.
    let (_ok, out, _err) = p.run(&["doctor"]);
    let row = out
        .lines()
        .find(|line| line.starts_with("harness") && line.split_whitespace().any(|f| f == "omp"))
        .unwrap_or_else(|| panic!("doctor has no harness row for omp:\n{out}"));
    assert!(
        row.contains("mx-plugin-omp"),
        "the doctor row must name the plugin's command, not the built-in's:\n{row}"
    );
}

#[test]
fn a_plugin_harness_overrides_a_builtin() {
    let p = Project::new("plugin-harness-override");
    write_harness_plugin(&p.dir, "omp", "an omp override", "mx-plugin-omp");

    let (ok, out, err) = p.run(&["config"]);
    assert!(ok, "{err}");
    let row = config_line(&out, "omp");
    assert!(
        row.contains("mx-plugin-omp"),
        "plugin should replace the built-in omp command:\n{row}"
    );
}