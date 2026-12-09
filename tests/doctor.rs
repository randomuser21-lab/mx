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

/// HA-02: doctor agrees with both `OpenCode` wiring locations - the file
/// `mx install opencode` writes at the root and the `.opencode/` file a
/// spawn's setup writes. Either one existing is wired.
#[test]
fn doctor_accepts_both_opencode_wiring_locations() {
    let p = Project::new("doctor-opencode-two");
    fs::create_dir_all(p.dir.join(".mx")).unwrap();
    fs::write(
        p.dir.join(".mx/config.toml"),
        "[general]\ndefault_harness = \"opencode\"\n\n[harnesses.opencode]\ncommand = \"echo\"\nprompt = \"{task}\"\n",
    )
    .unwrap();
    // Doctor reports every enabled harness, so assertions scope to
    // OpenCode's own mcp line.
    let mcp_line = |out: &str| {
        out.lines()
            .find(|line| {
                line.starts_with("mcp") && line.split_whitespace().nth(1) == Some("opencode")
            })
            .unwrap_or_else(|| panic!("no opencode mcp line: {out}"))
            .to_string()
    };
    let (ok, out, _) = p.run(&["doctor"]);
    assert!(ok, "{out}");
    assert!(
        mcp_line(&out).contains("unwired"),
        "no config anywhere yet: {out}"
    );

    fs::create_dir_all(p.dir.join(".opencode")).unwrap();
    fs::write(p.dir.join(".opencode/opencode.json"), "{}").unwrap();
    let (ok, out, _) = p.run(&["doctor"]);
    assert!(ok, "{out}");
    let line = mcp_line(&out);
    assert!(
        line.contains(&p.dir.join(".opencode/opencode.json").display().to_string()),
        "the .opencode location counts as wired: {line}"
    );
    assert!(!line.contains("unwired"), "{line}");

    fs::remove_file(p.dir.join(".opencode/opencode.json")).unwrap();
    fs::write(p.dir.join("opencode.json"), "{}").unwrap();
    let (ok, out, _) = p.run(&["doctor"]);
    assert!(ok, "{out}");
    let line = mcp_line(&out);
    assert!(
        line.contains(&p.dir.join("opencode.json").display().to_string()),
        "the root location counts as wired: {line}"
    );
    assert!(!line.contains("unwired"), "{line}");
}

/// HA-03: Claude's persistent wiring is the project `.mcp.json`, so
/// doctor names it (unwired before install, ok after) instead of the
/// dishonest n/a it used to print for a `wiring_path` of None.
#[test]
fn doctor_reports_claude_project_mcp_json_wiring() {
    let p = Project::new("doctor-claude-mcp");
    fs::create_dir_all(p.dir.join(".mx")).unwrap();
    fs::write(
        p.dir.join(".mx/config.toml"),
        "[general]\ndefault_harness = \"claude\"\n\n[harnesses.claude]\ncommand = \"echo\"\nprompt = \"{task}\"\n",
    )
    .unwrap();
    // Doctor reports every enabled harness, so assertions scope to
    // Claude's own mcp line.
    let mcp_line = |out: &str| {
        out.lines()
            .find(|line| {
                line.starts_with("mcp") && line.split_whitespace().nth(1) == Some("claude")
            })
            .unwrap_or_else(|| panic!("no claude mcp line: {out}"))
            .to_string()
    };
    let (ok, out, _) = p.run(&["doctor"]);
    assert!(ok, "{out}");
    let line = mcp_line(&out);
    assert!(line.contains("unwired"), "{line}");
    assert!(
        line.contains(".mcp.json"),
        "the project file is named: {line}"
    );
    assert!(!line.contains("n/a"), "claude wiring is not n/a: {line}");

    fs::write(p.dir.join(".mcp.json"), "{}").unwrap();
    let (ok, out, _) = p.run(&["doctor"]);
    assert!(ok, "{out}");
    let line = mcp_line(&out);
    assert!(!line.contains("unwired"), "{line}");
    assert!(line.contains(".mcp.json"), "{line}");
}

/// HA-03: Codex wiring is the global config, reported with its global
/// scope, and doctor warns (without failing) when the mx binary named
/// there is absent or no longer the running one - a stale global entry
/// otherwise breaks every Codex session on the machine in silence.
#[test]
fn doctor_codex_global_wiring_and_stale_mx_binary() {
    let p = Project::new("doctor-codex-stale");
    fs::create_dir_all(p.dir.join(".mx")).unwrap();
    fs::write(
        p.dir.join(".mx/config.toml"),
        "[general]\ndefault_harness = \"codex\"\n\n[harnesses.codex]\ncommand = \"echo\"\nargs = [\"-a\", \"never\", \"--no-alt-screen\"]\nprompt = \"{task}\"\n",
    )
    .unwrap();
    let home = p.dir.join("codex-home");
    fs::create_dir_all(&home).unwrap();
    let env = [("CODEX_HOME", home.to_str().unwrap())];
    let config = home.join("config.toml");

    let (ok, out, err) = p.run_extra(&["doctor"], &env);
    assert!(ok, "{err}: {out}");
    assert!(out.contains("global"), "scope is global: {out}");
    assert!(out.contains("unwired"), "no config yet: {out}");
    assert!(!out.contains("stale mx binary"), "{out}");

    fs::write(&config, "[mcp_servers.mx]\ncommand = \"/old/mx\"\n").unwrap();
    let (ok, out, err) = p.run_extra(&["doctor"], &env);
    assert!(ok, "a stale global binary warns, never fails: {err}: {out}");
    assert!(out.contains("stale mx binary"), "{out}");
    assert!(out.contains("/old/mx"), "the stale path is named: {out}");

    fs::write(
        &config,
        format!("[mcp_servers.mx]\ncommand = \"{}\"\n", mx().display()),
    )
    .unwrap();
    let (ok, out, err) = p.run_extra(&["doctor"], &env);
    assert!(ok, "{err}: {out}");
    assert!(
        !out.contains("stale mx binary"),
        "the current binary must not warn: {out}"
    );
}
