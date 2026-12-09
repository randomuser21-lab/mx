mod common;

use common::*;
use std::fs;
#[test]
fn doctor_fails_when_the_default_harness_is_missing() {
    let p = Project::new("doctor");
    fs::create_dir_all(p.dir.join(".mx")).unwrap();
    fs::write(
        p.dir.join(".mx/config.toml"),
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
    fs::create_dir_all(p.dir.join(".mx")).unwrap();
    fs::write(
        p.dir.join(".mx/config.toml"),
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
    fs::create_dir_all(p.dir.join(".mx")).unwrap();
    fs::write(
        p.dir.join(".mx/config.toml"),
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
    fs::create_dir_all(p.dir.join(".mx")).unwrap();
    fs::write(
        p.dir.join(".mx/config.toml"),
        "[general]\ndefault_harness = \"codex\"\n\n[harnesses.codex]\ncommand = \"echo\"\nargs = [\"-a\", \"never\", \"-s\", \"workspace-write\", \"--no-alt-screen\"]\nprompt = \"{task}\"\n",
    )
    .unwrap();
    let (ok, out, err) = p.run(&["doctor"]);
    assert!(ok, "{err}");
    assert!(!out.contains("no approval flag"), "{out}");
    assert!(!out.contains("no --no-alt-screen"), "{out}");
}

#[test]
fn doctor_reports_mcp_wiring() {
    let p = Project::new("doctor-mcp");
    fs::create_dir_all(p.dir.join(".mx")).unwrap();
    fs::write(
        p.dir.join(".mx/config.toml"),
        "[general]\ndefault_harness = \"pi\"\n\n[harnesses.pi]\ncommand = \"echo\"\nprompt = \"{task}\"\n",
    )
    .unwrap();
    let (ok, out, err) = p.run(&["doctor"]);
    assert!(ok, "{err}");
    assert!(out.contains("mcp         pi"), "{out}");
    assert!(out.contains("unwired"), "no .pi/mcp.json yet: {out}");
}

#[test]
fn doctor_reports_mcp_ok_and_missing_skipped() {
    let p = Project::new("doctor-mcp-ok");
    fs::create_dir_all(p.dir.join(".mx")).unwrap();
    fs::create_dir_all(p.dir.join(".pi")).unwrap();
    fs::write(p.dir.join(".pi/mcp.json"), "{}").unwrap();
    fs::write(
        p.dir.join(".mx/config.toml"),
        "[general]\ndefault_harness = \"pi\"\n\n[harnesses.pi]\ncommand = \"echo\"\nprompt = \"{task}\"\n\n[harnesses.nope]\ncommand = \"definitely-not-installed-mx\"\nprompt = \"{task}\"\n",
    )
    .unwrap();
    let (ok, out, err) = p.run(&["doctor"]);
    assert!(ok, "{err}");
    assert!(out.contains("mcp         pi       ok"), "{out}");
    assert!(!out.contains("mcp         pi       unwired"), "{out}");
    assert!(
        out.contains("mcp         nope     missing (skipped)"),
        "{out}"
    );
}

/// A pre-2.4 tmux still runs but mis-delivers bracketed paste and reports no
/// `window_activity`; doctor warns (never fails) so the operator can see it.
#[test]
fn doctor_warns_on_a_pre_2_4_tmux() {
    let p = Project::new("doctor-tmux-old");
    write_config(&p.dir);
    let (ok, out, err) = p.run_env(&["doctor"], &[("MX_FAKE_TMUX_VERSION", "tmux 2.3")]);
    assert!(ok, "{err}");
    assert!(out.contains("older than 2.4"), "{out}");

    // A modern server must not warn.
    let (ok, out, err) = p.run(&["doctor"]);
    assert!(ok, "{err}");
    assert!(!out.contains("older than 2.4"), "{out}");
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
    fs::create_dir_all(p.dir.join(".mx")).unwrap();
    fs::write(
        p.dir.join(".mx/config.toml"),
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
    // The root may be canonicalised, so pin the resolved suffix, not `p.dir`.
    assert!(out.contains("/agent"), "{out}");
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

/// CF-01 (shipped default is the global store): a leftover
/// `<root>/.mx/config.toml` must be warned about as ignored, never
/// silently loaded nor silently skipped, and `mx config`/`doctor`/
/// `init` must name the store path in effect. `run_global` never sets
/// `MX_STATE_MODE=local`; passing `""` pins that even if the ambient
/// test environment sets it.
#[test]
fn global_mode_warns_when_the_local_project_config_exists_but_is_ignored() {
    let p = Project::new("doctor-global-ignored-config");
    let local = p.dir.join(".mx/config.toml");
    fs::create_dir_all(local.parent().unwrap()).unwrap();
    let local_text = "[general]\ndefault_harness = \"claude\"\nsession_prefix = \"local-\"\n\n[harnesses.claude]\ncommand = \"echo\"\nprompt = \"{task}\"\n";
    fs::write(&local, local_text).unwrap();
    let state = p.dir.join("state-home");
    let home = p.dir.join("test-home");
    let xdg = p.dir.join("xdg");
    let envs: &[(&str, &str)] = &[
        ("MX_STATE_MODE", ""),
        ("HOME", home.to_str().unwrap()),
        ("XDG_CONFIG_HOME", xdg.to_str().unwrap()),
    ];

    // `mx config`: stdout names the global store path in effect and
    // the ignored local file; stderr carries the load warning; the
    // local `session_prefix` must not be in effect.
    let (ok, out, err) = p.run_global(&["config"], &state, envs);
    assert!(ok, "mx config must succeed in global mode: {err}");
    assert!(
        out.contains("state mode") && out.contains("global"),
        "config must name the mode in effect: {out}"
    );
    assert!(
        out.contains(&state.join("projects").display().to_string()),
        "project file in effect is the global store, not <root>/.mx: {out}"
    );
    assert!(
        out.contains("ignored") && out.contains(&local.display().to_string()),
        "config must call out the ignored local file: {out}"
    );
    assert!(
        err.contains("ignored")
            && err.contains(".mx/config.toml")
            && err.contains("MX_STATE_MODE=local"),
        "loading in global mode must warn on stderr: {err}"
    );
    assert!(
        out.contains("session prefix mx-") && !out.contains("session prefix local-"),
        "the local config must not be loaded in global mode: {out}"
    );

    // `mx doctor` goes through the same load: the warning shows there
    // too (its exit status also depends on the default harness binary
    // being installed, so only the warning is asserted).
    let (_ok, out, err) = p.run_global(&["doctor"], &state, envs);
    assert!(
        err.contains("ignored") || out.contains("ignored"),
        "doctor must surface the ignored local config: out={out} err={err}"
    );

    // `mx init` writes the store copy and warns, leaving the local
    // file byte-identical instead of pretending it is the config.
    let (ok, out, err) = p.run_global(&["init"], &state, envs);
    assert!(ok, "init must succeed in global mode: {err}");
    assert!(err.contains("ignored"), "init must warn on stderr: {err}");
    assert!(
        out.contains(&state.join("projects").display().to_string()),
        "init must name the store path it wrote: {out}"
    );
    assert_eq!(
        fs::read_to_string(&local).unwrap(),
        local_text,
        "global init must not touch the local file it does not load"
    );
    let stored = fs::read_dir(state.join("projects"))
        .unwrap()
        .filter_map(|e| e.ok())
        .any(|e| e.path().join("config.toml").is_file());
    assert!(
        stored,
        "init must create the project config in the global store"
    );
}
