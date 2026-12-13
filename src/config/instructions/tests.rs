use super::*;

/// The block this project's own `AGENTS.md` carries is the one the binary
/// writes: without this guard a wording change updates the Rust source and
/// silently leaves the committed block stating the old rule.
#[test]
fn the_tracked_agents_block_matches_its_source() {
    assert!(
        include_str!("../../../AGENTS.md").contains(&instructions_text()),
        "regenerate the <!-- mx:begin --> block in AGENTS.md (mx install <harness>)"
    );
}

/// The harness list in the CLI brief is the registry's, never a second copy of
/// it: adding or removing a built-in has to move this line, because a stale
/// list is exactly what let the brief name a harness mx no longer ships.
#[test]
fn the_harness_list_in_the_brief_comes_from_the_registry() {
    let lines = capability_cli_lines();
    let start = lines
        .iter()
        .position(|l| l.starts_with("- HARNESS is "))
        .unwrap_or_else(|| panic!("no harness bullet in {lines:#?}"));
    // The bullet may wrap: take it up to the next one.
    let bullet: Vec<&str> = std::iter::once(lines[start].as_str())
        .chain(
            lines[start + 1..]
                .iter()
                .map(|l| l.as_str())
                .take_while(|l| !l.starts_with("- ")),
        )
        .collect();
    let flat = bullet
        .iter()
        .map(|l| l.trim())
        .collect::<Vec<_>>()
        .join(" ");
    let flat = flat.strip_prefix("- ").unwrap().to_string();
    // Every rendered line stays inside the width the rest of the block uses.
    for line in &bullet {
        assert!(
            line.chars().count() <= CLI_LINE_WIDTH,
            "harness line is {} columns: {line}",
            line.chars().count()
        );
    }
    // The listed names, in order, must be exactly the registry's: a name that
    // left the registry may not linger, and one that joined must appear.
    let (listed, tail) = flat
        .split_once("; NAME is ")
        .unwrap_or_else(|| panic!("unexpected shape: {flat}"));
    assert_eq!(tail, "a short role name.");
    let listed: Vec<&str> = listed
        .strip_prefix("HARNESS is ")
        .expect("the bullet states the harness list")
        .split(", ")
        .flat_map(|part| part.split(" or "))
        .collect();
    let registry_names = crate::harness::builtin_names();
    let registry: Vec<&str> = registry_names.split(", ").collect();
    assert_eq!(
        listed, registry,
        "the brief and the harness registry disagree:\n{flat}"
    );
    // Belt and braces: the joined form a reader sees names every built-in.
    let rendered = lines.join("\n");
    for name in &registry {
        assert!(rendered.contains(name), "the brief omits {name}");
    }
}

/// Every rendered line stays inside the block's measure. The harness bullet was
/// the only width-checked line while a rewritten sentence grew past 80 columns
/// unnoticed.
#[test]
fn every_block_line_stays_inside_the_measure() {
    for line in capability_lines_for() {
        assert!(
            line.chars().count() <= BLOCK_MAX_WIDTH,
            "{} columns: {line}",
            line.chars().count()
        );
    }
    for line in instructions_text().lines() {
        assert!(
            line.chars().count() <= BLOCK_MAX_WIDTH,
            "{} columns: {line}",
            line.chars().count()
        );
    }
}

/// The decision rule is the one thing every surface must state identically:
/// the system brief and the project block. Wording them separately is what let
/// them contradict each other.
#[test]
fn every_surface_states_the_same_rule() {
    fn flatten(text: &str) -> String {
        let mut out = String::new();
        for raw in text.lines() {
            let line = raw.trim();
            let line = line.strip_prefix("- ").unwrap_or(line);
            if line.is_empty() {
                continue;
            }
            if !out.is_empty() {
                out.push(' ');
            }
            out.push_str(line);
        }
        out
    }
    let rule = flatten(&capability_rule_lines().join("\n"));
    for (surface, text) in [
        (
            "brief",
            crate::config::brief(&vars()),
        ),
        ("project block", instructions_body()),
    ] {
        assert!(
            flatten(&text).contains(&rule),
            "{surface} does not state the canonical rule"
        );
    }
    // The retired wording said the opposite of the rule ("built-in subagents
    // remain available" without a criterion). It is checked on every surface,
    // including the config `mx init` writes: that file is the first place a user
    // reads the rule, and it carried the retired sentence for longer than the
    // brief did.
    for banned in ["built-in subagents", "Built-in subagents", "shares your context"] {
        for (surface, text) in [
            ("brief", crate::config::brief(&vars())),
            ("project block", instructions_body()),
            (
                "orchestrator notes",
                crate::config::orchestrator_instructions(),
            ),
            ("generated config", crate::config::default_config_text()),
        ] {
            assert!(
                !text.contains(banned),
                "{surface} still carries the retired wording `{banned}`"
            );
        }
    }
}

/// Nothing in the text a harness reads may advertise a control surface mx no
/// longer has: a worker is steered through the CLI alone.
#[test]
fn no_surface_advertises_a_tool_control_surface() {
    for (surface, text) in [
        ("brief", crate::config::brief(&vars())),
        ("project block", instructions_body()),
        (
            "orchestrator notes",
            crate::config::orchestrator_instructions(),
        ),
        ("generated config", crate::config::default_config_text()),
    ] {
        for banned in [
            "spawn_worker(",
            "wait_workers",
            "read_worker",
            "message_parent(",
        ] {
            assert!(
                !text.contains(banned),
                "{surface} still advertises `{banned}`:\n{text}"
            );
        }
    }
}

fn vars() -> crate::config::Vars<'static> {
    crate::config::Vars {
        name: "n",
        task: "t",
        dir: "/tmp",
        session: "mx-n",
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
fn instructions_are_merged_once() {
    let root = crate::util::TempRoot::new("instr");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("AGENTS.md"), "# Existing project rules\n").unwrap();
    write_instructions(&root, "AGENTS.md").unwrap();
    write_instructions(&root, "AGENTS.md").unwrap();
    let text = std::fs::read_to_string(root.join("AGENTS.md")).unwrap();
    assert!(text.contains("# Existing project rules"));
    assert_eq!(text.matches(INSTRUCTIONS_BEGIN).count(), 1);
    assert!(text.contains("mx worker spawn"));
    assert!(text.contains("mx worker wait"));
    assert!(text.contains("mx worker submit-result"));
}

#[test]
fn instruction_splice_stays_idempotent() {
    let root = crate::util::TempRoot::new("instr-idem");
    let path = root.join("AGENTS.md");
    // The shape AGENTS.md really has: the generated block, then project
    // rules. Splitting the block off without rebuilding the separator made
    // every run add one blank line here.
    std::fs::write(
        &path,
        format!("{}\n\n# Existing project rules\n", instructions_text()),
    )
    .unwrap();
    write_instructions(&root, "AGENTS.md").unwrap();
    let first = std::fs::read(&path).unwrap();
    write_instructions(&root, "AGENTS.md").unwrap();
    let second = std::fs::read(&path).unwrap();
    assert_eq!(
        first,
        second,
        "the second run changed the file:\n{}",
        String::from_utf8_lossy(&second)
    );
    let text = String::from_utf8(second).unwrap();
    assert_eq!(text.matches(INSTRUCTIONS_END).count(), 1);
    assert!(
        text.contains(&format!("{INSTRUCTIONS_END}\n\n# Existing project rules")),
        "expected exactly one blank line after the marker:\n{text}"
    );
    assert!(
        !text.contains("\n\n\n"),
        "found three consecutive newlines:\n{text}"
    );
}

/// A file mx cannot read is never replaced: an I/O or UTF-8 error must fail
/// the install and leave the user's text untouched.
#[test]
fn an_unreadable_instructions_file_is_left_alone() {
    let root = crate::util::TempRoot::new("instr-utf8");
    let path = root.join("CLAUDE.md");
    std::fs::write(&path, b"\xff\xfe not utf8\n").unwrap();
    let before = std::fs::read(&path).unwrap();
    assert!(write_instructions(&root, "CLAUDE.md").is_err());
    assert_eq!(std::fs::read(&path).unwrap(), before, "the file was overwritten");
}

#[test]
fn install_result_reports_the_instructions_file_it_wrote() {
    let root = crate::util::TempRoot::new("instr-install");
    let files = install_result(&root, vec![], "AGENTS.md").unwrap();
    assert_eq!(files, vec![root.join("AGENTS.md")]);
    assert!(root.join("AGENTS.md").is_file());
}
