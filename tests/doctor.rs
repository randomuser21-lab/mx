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
