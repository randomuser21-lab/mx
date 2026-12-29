use crate::config::{brief, default_config_text, orchestrator_instructions, Config, Vars};

#[test]
fn omp_brief_args_migrate_the_legacy_vector_only() {
    let mut cfg = Config::default();
    let omp = cfg.harnesses.iter_mut().find(|h| h.name == "omp").unwrap();
    omp.brief_args = vec!["--append-system-prompt".into(), "{brief}".into()];
    cfg.normalize().unwrap();
    assert!(cfg.harness("omp").unwrap().brief_args.is_empty());

    let mut cfg = Config::default();
    let omp = cfg.harnesses.iter_mut().find(|h| h.name == "omp").unwrap();
    omp.brief_args = vec!["--custom".into(), "{brief}".into()];
    cfg.normalize().unwrap();
    assert_eq!(
        cfg.harness("omp").unwrap().brief_args,
        vec!["--custom", "{brief}"]
    );
}

#[test]
fn unknown_placeholders_are_rejected_at_normalize() {
    // A typo'd placeholder used to stay literal and fail late at spawn;
    // load must now name the harness, the field still carries the
    // placeholder, and the known list.
    for (field, break_it) in [
        ("prompt", 0usize),
        ("command", 1),
        ("args", 2),
        ("brief_args", 3),
        ("resume_args", 4),
        ("model_args", 5),
    ] {
        let mut cfg = Config::default();
        let h = cfg
            .harnesses
            .iter_mut()
            .find(|h| h.name == "claude")
            .unwrap();
        match break_it {
            0 => h.prompt = "{hom}".to_string(),
            1 => h.command = "{hom}/bin/claude".to_string(),
            2 => h.args = vec!["{unknown_thing}".to_string()],
            3 => h.brief_args = vec!["{unknown_thing}".to_string()],
            4 => h.resume_args = vec!["{unknown_thing}".to_string()],
            _ => h.model_args = vec!["--model={model}".to_string(), "--label={bogus}".to_string()],
        }
        let err = cfg.normalize().expect_err(field);
        assert!(err.contains("claude"), "{field}: {err}");
        assert!(err.contains("unknown placeholder"), "{field}: {err}");
        assert!(
            err.contains("{hom}") || err.contains("{unknown_thing}") || err.contains("{bogus}"),
            "{field}: {err}"
        );
        assert!(err.contains("{objective_text}"), "{field}: {err}");
    }
}

#[test]
fn known_placeholders_pass_normalize() {
    let mut cfg = Config::default();
    let h = cfg
        .harnesses
        .iter_mut()
        .find(|h| h.name == "claude")
        .unwrap();
    h.command = "{home}/bin/claude".to_string();
    h.args = vec!["{name}".to_string(), "{dir}".to_string()];
    h.prompt = "{task} {objective_text} {objective} {session} {orchestrator} {parent} {root} {runtime} {uid}".to_string();
    h.brief_args = vec!["--append-system-prompt".to_string(), "{brief}".to_string()];
    h.resume_args = vec!["--resume".to_string(), "{session}".to_string()];
    h.model_args = vec!["--model".to_string(), "{model}".to_string()];
    cfg.normalize().unwrap();

    // Non-identifier brace text is literal, not a placeholder attempt:
    // `{{task}}` (used by test fixtures) and JSON-ish text stay allowed.
    let mut cfg = Config::default();
    let h = cfg
        .harnesses
        .iter_mut()
        .find(|h| h.name == "claude")
        .unwrap();
    h.prompt = "{{task}} {\"a\": 1}".to_string();
    cfg.normalize().unwrap();
}

#[test]
fn empty_session_prefix_is_an_explicit_error() {
    for bad in ["", "   "] {
        let mut cfg = Config::default();
        cfg.general.session_prefix = bad.to_string();
        let err = cfg.normalize().expect_err("empty prefix must fail");
        assert!(err.contains("session_prefix"), "{err}");
        assert!(err.contains("must not be empty"), "{err}");
    }
}

#[test]
fn generated_config_does_not_append_the_brief_to_omp() {
    let text = default_config_text();
    let omp = text.split("[harnesses.omp]").nth(1).unwrap();
    let omp = omp.split("[harnesses.").next().unwrap();
    assert!(omp.contains("brief_args = []"), "{omp}");
    assert!(!omp.contains("--append-system-prompt"), "{omp}");
}

/// The brief fixture: one worker, no parent, no objective, so the completion
/// and capability sections are the only variable parts.
fn test_vars() -> Vars<'static> {
    Vars {
        name: "r",
        task: "x",
        dir: "/tmp",
        session: "mx-r",
        orchestrator: "main",
        parent: "",
        root: "/tmp",
        brief: "",
        plan_args: &[],
        home: "",
        uid: "",
        runtime: "",
        objective: "",
        objective_text: "",
        model: "",
    }
}

#[test]
fn brief_names_one_completion_protocol() {
    let vars = test_vars();
    let text = brief(&vars);
    // One writer, one step: the outbox line and the status.
    assert!(
        text.contains("Finish with `mx worker submit-result"),
        "brief was:\n{text}"
    );
    assert!(!text.contains("mx worker status done"), "{text}");
    assert!(!text.contains("set your status to done"), "{text}");
    // The inbox contract is at-least-once, never "consumed after one read";
    // the brief is too small to restate it, so it must not contradict it.
    assert!(!text.contains("then it is consumed"), "{text}");
    // No claim that `--help` advertises unimplemented capabilities: an
    // unimplemented flag is refused, not listed.
    assert!(!text.contains("not implemented"), "{text}");
    assert!(!text.contains("not-yet-implemented"), "{text}");
    // `killed` is not a writable state (`worker/status.rs` refuses it).
    assert!(!text.contains("paused|killed"), "{text}");
    // The orchestrator half points at the same protocol.
    let notes = orchestrator_instructions();
    assert!(notes.contains("mx worker submit-result"), "{notes}");
    assert!(notes.contains("mx worker inbox"), "{notes}");
    assert!(!notes.contains("mx worker status done"), "{notes}");
    assert!(!notes.contains("not implemented"), "{notes}");
    assert!(!notes.contains("paused|killed"), "{notes}");
}

#[test]
fn brief_and_instructions_name_the_cli_verbs() {
    let vars = test_vars();
    let brief_text = brief(&vars);
    let instructions = orchestrator_instructions();
    // The brief is a pointer, so it names only the commands a worker cannot
    // work without: how to look mx up, and how to report back.
    for command in ["mx worker submit-result", "mx worker inbox"] {
        assert!(brief_text.contains(command), "{command} missing from brief");
    }
    // `mx worker spawn` belongs to the orchestrator's notes, not to a worker.
    assert!(!brief_text.contains("mx worker spawn"), "{brief_text}");
    for command in [
        "mx worker spawn",
        "mx worker submit-result",
        "mx worker inbox",
    ] {
        assert!(
            instructions.contains(command),
            "{command} missing from orchestrator instructions"
        );
    }
    assert!(!brief_text.contains("mx status done"));
    assert!(!instructions.contains("mx status done"));
}

#[test]
fn orchestrator_instructions_point_at_the_supervision_skill() {
    let notes = orchestrator_instructions();
    assert!(
        notes.contains("orchestrator-supervision"),
        "the orchestrator must be told about the supervision skill"
    );
    let pointer = notes
        .find("Before your first `mx worker spawn`")
        .expect("the pointer must land before the first spawn");
    let example = notes
        .find("Create a worker:")
        .expect("the spawn example must still be there");
    assert!(
        pointer < example,
        "the skill pointer must precede the first spawn example"
    );
    assert!(
        notes.contains("mx orchestrator-skill"),
        "every harness needs the universal command, not an OpenCode skill ID"
    );
    assert!(
        notes.contains("mx orchestrator-skill --checklist"),
        "the deeper reference must be reachable without the skill file"
    );
}

#[test]
fn supervision_skill_is_discoverable_and_names_real_verbs() {
    const SKILL: &str = include_str!("../../../.opencode/skills/orchestrator-supervision/SKILL.md");
    assert!(SKILL.starts_with("---\n"), "skill needs YAML frontmatter");
    assert!(
        SKILL.contains("description:"),
        "skills without a description are not advertised"
    );
    for verb in [
        "mx worker spawn",
        "mx worker wait",
        "mx worker capture",
        "mx worker send",
    ] {
        assert!(SKILL.contains(verb), "skill omits `{verb}`");
    }
    assert!(
        SKILL.contains("references/supervision-checklist.md"),
        "the deep checklist must be reachable from the skill"
    );
}

#[test]
fn codex_defaults_run_unattended_and_keep_scrollback() {
    let cfg = Config::default();
    let codex = cfg.harness("codex").unwrap();
    assert_eq!(
        codex.args,
        vec!["-a", "never", "-s", "workspace-write", "--no-alt-screen"]
    );
}

#[test]
fn generated_config_writes_the_harness_args() {
    let text = default_config_text();
    let codex = text.split("[harnesses.codex]").nth(1).unwrap();
    let codex = codex.split("[harnesses.").next().unwrap();
    assert!(
        codex.contains(r#"args = ["-a", "never", "-s", "workspace-write", "--no-alt-screen"]"#),
        "{codex}"
    );
    // The other harnesses keep an explicit empty list rather than losing
    // the key: a missing key inherits the default, which is not the same.
    let claude = text.split("[harnesses.claude]").nth(1).unwrap();
    let claude = claude.split("[harnesses.").next().unwrap();
    assert!(claude.contains("args = []"), "{claude}");
}
