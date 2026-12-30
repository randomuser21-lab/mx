use crate::common::*;
use std::fs;

/// The legacy spellings used to dispatch straight to `cmd_list/cmd_kill`, so a
/// restricted worker could read and kill through them.
/// `--root=/dir` was treated as an unknown command.
#[test]
fn root_equals_form_is_accepted() {
    let p = Project::new("root-eq");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&[&format!("--root={}", p.dir.display()), "worker", "list"]);
    assert!(ok, "{err}");
}

/// `mx help prompt` printed the generic overview while `mx prompt --help`
/// silently ran the command. Both must answer with the page now.
#[test]
fn orchestrator_prompt_has_a_help_page() {
    let p = Project::new("prompt-help");
    let (ok, out, err) = p.run(&["help", "prompt"]);
    assert!(ok, "{err}");
    assert!(out.contains("orchestrator-prompt"), "{out}");
    let (ok, out, err) = p.run(&["orchestrator-prompt", "--help"]);
    assert!(ok, "{err}");
    assert!(
        out.contains("Usage:") && out.contains("orchestrator-prompt"),
        "{out}"
    );
}

/// The playbook is compiled into mx, so a harness that has no skill tool still
/// reaches the same text with a plain shell command.
#[test]
fn orchestrator_skill_is_printable_from_any_harness() {
    let p = Project::new("skill-help");
    let (ok, out, err) = p.run(&["help", "orchestrator-skill"]);
    assert!(ok, "{err}");
    assert!(out.contains("mx orchestrator-skill"), "{out}");

    let (ok, out, err) = p.run(&["orchestrator-skill", "--help"]);
    assert!(ok, "{err}");
    assert!(out.contains("--checklist"), "{out}");

    let (ok, out, err) = p.run(&["orchestrator-skill"]);
    assert!(ok, "{err}");
    assert!(out.contains("# Orchestrator supervision"), "{out}");
    assert!(
        !out.starts_with("---"),
        "frontmatter leaked into stdout: {out}"
    );
    assert!(out.contains("mx orchestrator-skill"), "{out}");

    let (ok, out, err) = p.run(&["supervision"]);
    assert!(ok, "{err}");
    assert_eq!(out, p.run(&["orchestrator-skill"]).1);

    let (ok, out, err) = p.run(&["orchestrator-skill", "--checklist"]);
    assert!(ok, "{err}");
    assert!(out.contains("Anti-patterns"), "{out}");

    let (ok, _, err) = p.run(&["orchestrator-skill", "--bogus"]);
    assert!(!ok, "an unknown flag must not print the playbook silently");
    assert!(err.contains("unknown option"), "{err}");
}

/// `mx config` is the page a reader opens to find out *which* file to fix, and
/// the state directory is the path every other command points into (`mx log`,
/// `mx objective`, the brief). It used to be missing, and the parse error used
/// to be the end of the command instead of its answer.
#[test]
fn config_names_the_state_dir_and_survives_a_broken_config() {
    let p = Project::new("config-broken");
    write_config(&p.dir);
    let (ok, out, err) = p.run(&["config"]);
    assert!(ok, "{err}");
    assert!(out.contains("state dir"), "{out}");
    assert!(out.contains("project file"), "{out}");

    // A config the parser rejects: the paths still print, and the error stays
    // the one sanitized stderr line every command emits.
    // An unterminated value: the parser cannot load this file at all.
    fs::write(
        state_dir(&p.dir).join("config.toml"),
        "[general]\nsession_prefix = \"mx-\n",
    )
    .unwrap();
    let (ok, out, err) = p.run(&["config"]);
    assert!(!ok, "a broken config must not read as healthy");
    assert!(out.contains("project file"), "{out}");
    assert!(out.contains("state dir"), "{out}");
    assert_eq!(err.lines().count(), 1, "one error is one line: {err:?}");
}

/// `worker open --print`/`--json` is the scriptable form: an agent has no tty
/// to attach with, and the record already carries the session and the socket.
#[test]
fn worker_open_can_print_its_target_instead_of_attaching() {
    let p = Project::new("open-print");
    write_config(&p.dir);
    spawn_one(&p, "target");
    let (ok, out, err) = p.run(&["worker", "open", "target", "--print"]);
    assert!(ok, "{err}");
    assert_eq!(out.lines().next(), Some("mx-target"), "{out}");
    let (ok, out, err) = p.run(&["worker", "open", "target", "--json"]);
    assert!(ok, "{err}");
    assert!(out.contains("\"name\":\"target\""), "{out}");
    assert!(out.contains("\"session\":\"mx-target\""), "{out}");
    assert!(out.contains("\"socket\":\""), "{out}");
    // The bare form still attaches (the fake tmux records the attempt).
    let (ok, _, err) = p.run(&["worker", "open", "target"]);
    assert!(ok, "{err}");
}

/// `mx doctor` names the one command that fixes a project with no installed
/// instructions block, and stops warning once it is there.
#[test]
fn doctor_points_at_install_when_the_block_is_missing() {
    let p = Project::new("doctor-install");
    write_config(&p.dir);
    let (ok, out, _err) = p.run(&["doctor"]);
    assert!(ok, "a missing block is a warning, not a failure: {out}");
    assert!(out.contains("no <!-- mx:begin --> block"), "{out}");
    assert!(out.contains("mx install claude"), "{out}");
    let (ok, _, err) = p.run(&["install", "claude"]);
    assert!(ok, "{err}");
    let (ok, out, _err) = p.run(&["doctor"]);
    assert!(ok);
    assert!(!out.contains("no <!-- mx:begin -->"), "{out}");
}
