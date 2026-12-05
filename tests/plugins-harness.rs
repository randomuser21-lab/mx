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

#[test]
fn doctor_reports_a_plugin_harness() {
    let p = Project::new("plugin-harness-doctor");
    // The binary must exist: `doctor` fails on a harness whose command is
    // missing, which is a different problem from the one under test.
    install_fake_bin(&p);
    write_harness_plugin(&p.dir, "plug", "a plugin harness", FAKE_BIN);
    // `doctor` fails when the default harness is not installed, which is a
    // property of the machine, not of the plugin: name the plugin as the
    // default so the only thing left to report is the plugin row itself.
    fs::write(
        p.dir.join(".mx/config.toml"),
        "[general]\ndefault_harness = \"plug\"\n",
    )
    .unwrap();

    let (ok, out, err) = p.run(&["doctor"]);
    assert!(ok, "{err}");
    let row = out
        .lines()
        .find(|line| line.starts_with("harness") && line.split_whitespace().any(|f| f == "plug"))
        .unwrap_or_else(|| panic!("doctor has no harness row for plug:\n{out}"));
    assert!(row.contains("plug"), "{row}");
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