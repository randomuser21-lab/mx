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
fn generated_config_does_not_append_the_brief_to_omp() {
    let text = default_config_text();
    let omp = text.split("[harnesses.omp]").nth(1).unwrap();
    let omp = omp.split("[harnesses.").next().unwrap();
    assert!(omp.contains("brief_args = []"), "{omp}");
    assert!(!omp.contains("--append-system-prompt"), "{omp}");
}

#[test]
fn brief_and_instructions_name_every_tool() {
    let vars = Vars {
        name: "r",
        task: "x",
        dir: "/tmp",
        session: "mx-r",
        orchestrator: "main",
        parent: "",
        root: "/tmp",
        brief: "",
        mcp_args: &[],
        prime_session_file: "",
        prime_session_id: "",
        home: "",
        uid: "",
        runtime: "",
        objective: "",
        objective_text: "",
        model: "",
    };
    let brief_text = brief(&vars, &crate::policy::ToolPolicy::all());
    let instructions = orchestrator_instructions();
    for name in crate::mcpconfig::TOOL_NAMES
        .iter()
        .copied()
        .chain(std::iter::once(crate::mcpconfig::FEEDBACK_TOOL))
    {
        assert!(brief_text.contains(name), "{} missing from brief", name);
        assert!(
            instructions.contains(name),
            "{} missing from orchestrator instructions",
            name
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
fn supervision_skill_is_discoverable_and_names_real_tools() {
    const SKILL: &str =
        include_str!("../../../.opencode/skills/orchestrator-supervision/SKILL.md");
    assert!(SKILL.starts_with("---\n"), "skill needs YAML frontmatter");
    assert!(
        SKILL.contains("description:"),
        "skills without a description are not advertised"
    );
    for tool in [
        "spawn_worker",
        "wait_workers",
        "read_worker",
        "message_worker",
    ] {
        assert!(SKILL.contains(tool), "skill omits the {} tool", tool);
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