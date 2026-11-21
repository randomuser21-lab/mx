mod common;

use std::fs;
use common::*;
#[test]
fn doctor_fails_when_the_default_harness_is_missing() {
    let p = Project::new("doctor");
    fs::create_dir_all(p.dir.join(".multiplexeur")).unwrap();
    fs::write(
        p.dir.join(".multiplexeur/config.toml"),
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
    fs::create_dir_all(p.dir.join(".multiplexeur")).unwrap();
    fs::write(
        p.dir.join(".multiplexeur/config.toml"),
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
    fs::create_dir_all(p.dir.join(".multiplexeur")).unwrap();
    fs::write(
        p.dir.join(".multiplexeur/config.toml"),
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
    fs::create_dir_all(p.dir.join(".multiplexeur")).unwrap();
    fs::write(
        p.dir.join(".multiplexeur/config.toml"),
        "[general]\ndefault_harness = \"codex\"\n\n[harnesses.codex]\ncommand = \"echo\"\nargs = [\"-a\", \"never\", \"-s\", \"workspace-write\", \"--no-alt-screen\"]\nprompt = \"{task}\"\n",
    )
    .unwrap();
    let (ok, out, err) = p.run(&["doctor"]);
    assert!(ok, "{err}");
    assert!(!out.contains("no approval flag"), "{out}");
    assert!(!out.contains("no --no-alt-screen"), "{out}");
}
