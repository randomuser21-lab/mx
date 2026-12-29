mod common;

use common::*;
use std::fs;
#[test]
fn doctor_fails_when_the_default_harness_is_missing() {
    let p = Project::new("doctor");
    fs::create_dir_all(state_dir(&p.dir)).unwrap();
    fs::write(
        state_dir(&p.dir).join("config.toml"),
        "[general]\ndefault_harness = \"claude\"\n\n[harnesses.claude]\ncommand = \"definitely-not-installed-mx\"\nprompt = \"{task}\"\n",
    )
    .unwrap();
    let (ok, out, err) = p.run(&["doctor"]);
    assert!(!ok);
    assert!(out.contains("missing"), "{out}");
    assert!(err.contains("problem"), "{err}");
}

#[test]
fn doctor_warns_about_an_unattended_codex_misconfiguration() {
    let p = Project::new("doctor-codex");
    fs::create_dir_all(state_dir(&p.dir)).unwrap();
    fs::write(
        state_dir(&p.dir).join("config.toml"),
        // `args = []` is what an older mx wrote: it inherits nothing, so the
        // worker would launch with no approval flag and no --no-alt-screen.
        "[general]\ndefault_harness = \"codex\"\n\n[harnesses.codex]\ncommand = \"echo\"\nargs = []\nprompt = \"{task}\"\n",
    )
    .unwrap();
    let (ok, out, err) = p.run(&["doctor"]);
    assert!(ok, "doctor must warn, not fail: {err}");
    assert!(out.contains("no approval flag"), "{out}");
    assert!(out.contains("--no-alt-screen"), "{out}");
}

#[test]
fn doctor_still_warns_for_on_request_approval() {
    let p = Project::new("doctor-codex-ask");
    fs::create_dir_all(state_dir(&p.dir)).unwrap();
    fs::write(
        state_dir(&p.dir).join("config.toml"),
        "[general]\ndefault_harness = \"codex\"\n\n[harnesses.codex]\ncommand = \"echo\"\nargs = [\"-a\", \"on-request\", \"--no-alt-screen\"]\nprompt = \"{task}\"\n",
    )
    .unwrap();
    let (ok, out, err) = p.run(&["doctor"]);
    assert!(ok, "{err}");
    assert!(out.contains("no approval flag"), "{out}");
}

#[test]
fn doctor_accepts_an_unattended_codex_configuration() {
    let p = Project::new("doctor-codex-ok");
    fs::create_dir_all(state_dir(&p.dir)).unwrap();
    fs::write(
        state_dir(&p.dir).join("config.toml"),
        "[general]\ndefault_harness = \"codex\"\n\n[harnesses.codex]\ncommand = \"echo\"\nargs = [\"-a\", \"never\", \"-s\", \"workspace-write\", \"--no-alt-screen\"]\nprompt = \"{task}\"\n",
    )
    .unwrap();
    let (ok, out, err) = p.run(&["doctor"]);
    assert!(ok, "{err}");
    assert!(!out.contains("no approval flag"), "{out}");
    assert!(!out.contains("no --no-alt-screen"), "{out}");
}

#[test]
fn doctor_warns_on_a_pre_2_6_tmux() {
    let p = Project::new("doctor-tmux-old");
    write_config(&p.dir);
    let (ok, out, err) = p.run_env(&["doctor"], &[("MX_FAKE_TMUX_VERSION", "tmux 2.5")]);
    assert!(ok, "{err}");
    assert!(out.contains("older than 2.6"), "{out}");

    // A modern server must not warn.
    let (ok, out, err) = p.run(&["doctor"]);
    assert!(ok, "{err}");
    assert!(!out.contains("older than 2.6"), "{out}");
}

/// The project config moved to the state directory. One left in the project is
/// ignored, and an edit to it would do nothing without a word.
#[test]
fn doctor_reports_a_project_config_that_is_not_read() {
    let p = Project::new("doctor-old-config");
    let (_, out, _) = p.run(&["doctor"]);
    assert!(!out.contains("is not read"), "{out}");
    std::fs::create_dir_all(p.dir.join(".mx")).unwrap();
    std::fs::write(p.dir.join(".mx/config.toml"), "[general]\n").unwrap();
    let (_, out, _) = p.run(&["doctor"]);
    assert!(out.contains(".mx/config.toml is not read"), "{out}");
}

/// Write an executable file (creating its parents) for a doctor fixture.
fn write_executable(path: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt;
    fs::create_dir_all(path.parent().expect("a parent directory")).unwrap();
    fs::write(path, "#!/bin/sh\nexit 0\n").unwrap();
    let mut perms = fs::metadata(path).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(path, perms).unwrap();
}

fn doctor_config(p: &Project, harness: &str, command: &str) {
    fs::create_dir_all(state_dir(&p.dir)).unwrap();
    fs::write(
        state_dir(&p.dir).join("config.toml"),
        format!(
            "[general]\ndefault_harness = \"{harness}\"\n\n[harnesses.{harness}]\ncommand = \"{command}\"\nprompt = \"{{task}}\"\n"
        ),
    )
    .unwrap();
}

/// CF-02: spawn runs the expanded command as ONE quoted executable, so
/// doctor must resolve that whole string — a path with spaces is one binary,
/// not its first token (`/opt/My` was the old false "missing").
#[test]
fn doctor_finds_a_harness_binary_whose_path_contains_spaces() {
    let p = Project::new("doctor-spaces");
    let agent = p.dir.join("My Tools").join("agent");
    write_executable(&agent);
    doctor_config(&p, "agent", &agent.display().to_string());
    let (ok, out, err) = p.run(&["doctor"]);
    assert!(ok, "a spaced path is one executable: {err}\n{out}");
    assert!(out.contains(&agent.display().to_string()), "{out}");
}

/// CF-02: `{home}` expands with the spawn's real home (the test harness
/// sets `HOME` to `test-home`), so the literal `{home}/bin/agent` the old
/// doctor looked for on PATH is found where spawn would run it.
#[test]
fn doctor_expands_the_home_placeholder_in_a_harness_command() {
    let p = Project::new("doctor-home");
    let agent = p.dir.join("test-home").join("bin").join("agent");
    write_executable(&agent);
    doctor_config(&p, "agent", "{home}/bin/agent");
    let (ok, out, err) = p.run(&["doctor"]);
    assert!(ok, "{{home}} must expand as at spawn: {err}\n{out}");
    assert!(out.contains(&agent.display().to_string()), "{out}");
}

/// CF-02: `{root}` expands with the project root, as at spawn.
#[test]
fn doctor_expands_the_root_placeholder_in_a_harness_command() {
    let p = Project::new("doctor-root");
    let agent = p.dir.join("agent");
    write_executable(&agent);
    doctor_config(&p, "agent", "{root}/agent");
    let (ok, out, err) = p.run(&["doctor"]);
    assert!(ok, "{{root}} must expand as at spawn: {err}\n{out}");
    // The root may be canonicalised, so pin the resolved path, not `p.dir`
    // alone -- and pin that the placeholder is gone: `contains("/agent")`
    // passed just as well when doctor printed the unexpanded `{root}/agent`.
    assert!(
        out.contains(&agent.display().to_string()),
        "doctor printed no resolved path: {out}"
    );
    assert!(
        !out.contains("{root}"),
        "doctor printed the raw placeholder: {out}"
    );
}

/// CF-02: `command = "echo --foo"` is ONE executable literally named
/// `echo --foo` (spawn quotes it whole), not `echo` with an argument — even
/// though `echo` is on PATH, doctor must report it missing and fail, where
/// the old first-token reading was a false "ok".
#[test]
fn doctor_treats_a_command_with_embedded_args_as_one_missing_executable() {
    let p = Project::new("doctor-embedded-args");
    doctor_config(&p, "embedded", "echo --foo");
    let (ok, out, err) = p.run(&["doctor"]);
    assert!(!ok, "the whole command is the executable: {out}");
    assert!(out.contains("missing"), "{out}");
    assert!(out.contains("echo --foo"), "{out}");
    assert!(err.contains("problem"), "{err}");
}

/// The project config lives only in the global store: a leftover
/// `<root>/.mx/config.toml` is never loaded, and `mx config`/`doctor` name
/// the store path in effect.
#[test]
fn a_local_config_in_the_project_is_never_loaded() {
    let p = Project::new("doctor-local-config-ignored");
    fs::create_dir_all(p.dir.join(".mx")).unwrap();
    fs::write(
        p.dir.join(".mx/config.toml"),
        "[general]\ndefault_harness = \"claude\"\nsession_prefix = \"local-\"\n\n[harnesses.claude]\ncommand = \"echo\"\nprompt = \"{task}\"\n",
    )
    .unwrap();
    let state = p.dir.join("state-home");
    let home = p.dir.join("test-home");
    let xdg = p.dir.join("xdg");
    let envs: &[(&str, &str)] = &[
        ("HOME", home.to_str().unwrap()),
        ("XDG_CONFIG_HOME", xdg.to_str().unwrap()),
    ];

    let (ok, out, err) = p.run_global(&["config"], &state, envs);
    assert!(ok, "mx config must succeed: {err}");
    assert!(
        out.contains(&state.join("projects").display().to_string()),
        "project file in effect is the global store: {out}"
    );
    assert!(
        out.contains("session prefix mx-") && !out.contains("session prefix local-"),
        "the local config must not be loaded: {out}"
    );
}

/// P2-11: the version probe is the literal `-V` argv on the default
/// server — the fake answers it and doctor's verdict follows
/// `MX_FAKE_TMUX_VERSION`. Pinning the argv keeps a future probe shape
/// (`display-message -p` or a config-driven one) from silently bypassing
/// the knob every doctor fixture relies on.
#[test]
fn doctor_probes_the_version_with_the_literal_dash_v() {
    let p = Project::new("doctor-dash-v");
    write_config(&p.dir);
    let (ok, out, err) = p.run_env(&["doctor"], &[("MX_FAKE_TMUX_VERSION", "tmux 3.5")]);
    assert!(ok, "{err}");
    assert!(!out.contains("older than 2.6"), "{out}");
    let log = p.logged();
    assert!(
        log.lines().any(|l| l.trim() == "-V"),
        "doctor must ask the server with a bare `-V`: {log}"
    );
}

/// A worker lives on the server its record names, not on the one this doctor
/// run resolved.
#[test]
fn doctor_counts_the_sessions_of_every_recorded_socket() {
    let p = Project::new("doctor-sockets");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&[
        "--socket", "other", "worker", "spawn", "--name", "far", "--task", "x",
    ]);
    assert!(ok, "{err}");
    let (ok, out, err) = p.run(&["doctor"]);
    assert!(ok, "{err}");
    assert!(out.contains("1 tracked, 1 live"), "{out}");
}
