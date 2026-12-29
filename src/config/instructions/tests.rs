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
                .map(std::string::String::as_str)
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
    let block = capability_rule_lines()
        .into_iter()
        .chain(capability_cli_lines());
    for line in block {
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

/// The system brief is a pointer now, and it stays one: everything it used to
/// carry (the rule, the command list, the paths, the parent) is one shell
/// command away, and repeating it on every spawn was the whole problem. This
/// pins the size so the manual cannot creep back in.
#[test]
fn the_brief_stays_a_pointer() {
    let text = crate::config::brief(&vars());
    assert!(
        text.lines().count() <= 5,
        "brief grew to {} lines:\n{text}",
        text.lines().count()
    );
    assert!(
        text.len() <= 320,
        "brief grew to {} bytes:\n{text}",
        text.len()
    );
    // The two things a worker cannot discover on its own stay: that mx exists,
    // and the one command that reports back to the parent.
    assert!(text.contains("mx --help"), "{text}");
    // A worker sees only mx: the docs it points at are compiled in.
    assert!(text.contains("mx --docs"), "{text}");
    assert!(text.contains("mx worker submit-result"), "{text}");
    // The rule belongs to the project block alone.
    assert!(!text.contains("subagent"), "{text}");
}

/// The decision rule lives in the project block, the one surface a user reads
/// and edits on disk. It is rendered from the same functions the help pages
/// use, so the block cannot describe a verb the parser does not accept.
#[test]
fn the_project_block_states_the_rule() {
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
    let text = instructions_body();
    assert!(
        flatten(&text).contains(&rule),
        "the project block does not state the canonical rule"
    );
    // The retired wording said the opposite of the rule ("built-in subagents
    // remain available" without a criterion). It is checked on every surface,
    // including the config `mx init` writes: that file is the first place a user
    // reads the rule, and it carried the retired sentence for longer than the
    // brief did.
    for banned in [
        "built-in subagents",
        "Built-in subagents",
        "shares your context",
    ] {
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
///
/// The surfaces are the three mx writes into a harness's context *and* every
/// page compiled into the binary (`help::compiled_texts`). The pages were the
/// hole: `mx worker submit-result --help` still offered a tool call and a
/// ``CLI gate`` that the MCP removal had deleted, because this test only read
/// the brief and the notes.
#[test]
fn no_surface_advertises_a_tool_control_surface() {
    // The tool table as the removed server served it, plus the mechanism that
    // gated it. A name must not survive anywhere, not even in a sentence
    // saying it is gone: a reader who finds it will try to call it.
    // `spawn_team` is deliberately absent: the same spelling is a live
    // top-level alias of `mx worker spawn-team`, so the index advertises it.
    const REMOVED: [&str; 11] = [
        "spawn_worker",
        "list_workers",
        "list_models",
        "read_worker",
        "message_worker",
        "message_parent",
        "message_children",
        "message_objective",
        "set_worker_status",
        "wait_workers",
        "CLI gate",
    ];
    let mut surfaces: Vec<(String, String)> = vec![
        ("brief".to_string(), crate::config::brief(&vars())),
        ("project block".to_string(), instructions_body().clone()),
        (
            "orchestrator notes".to_string(),
            crate::config::orchestrator_instructions(),
        ),
    ];
    surfaces.extend(
        crate::vocabulary::help::compiled_texts()
            .into_iter()
            .map(|(name, text)| (name.to_string(), text.to_string())),
    );
    let mut problems = Vec::new();
    for (surface, text) in &surfaces {
        for banned in REMOVED {
            if text.contains(banned) {
                problems.push(format!("{surface} still advertises `{banned}`"));
            }
        }
    }
    assert!(
        problems.is_empty(),
        "a harness can read text mx no longer does:\n{}",
        problems.join("\n")
    );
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
    assert_eq!(
        std::fs::read(&path).unwrap(),
        before,
        "the file was overwritten"
    );
}

/// Only one begin line followed by one end line is a block mx may replace. Any
/// other shape used to delete or duplicate the user's text.
#[test]
fn a_damaged_block_is_refused_and_the_file_kept() {
    let (begin, end) = (INSTRUCTIONS_BEGIN, INSTRUCTIONS_END);
    for text in [
        format!("{begin}\nold\n\n# My rules\n"),
        format!("# My rules\n{end}\n"),
        format!("{end}\n# My rules\n{begin}\n"),
        format!("{begin}\n{begin}\nold\n{end}\n# My rules\n"),
    ] {
        let root = crate::util::TempRoot::new("instr-damaged");
        let path = root.join("AGENTS.md");
        std::fs::write(&path, &text).unwrap();
        let err = write_instructions(&root, "AGENTS.md").unwrap_err();
        assert!(err.contains("mx block is damaged"), "{err}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        assert!(!has_instructions_block(&root, "codex"));
    }
}

#[test]
fn prose_that_quotes_a_marker_is_not_a_marker() {
    let root = crate::util::TempRoot::new("instr-quoted");
    let path = root.join("AGENTS.md");
    let prose = format!("Do not edit the `{INSTRUCTIONS_BEGIN}` block.\n\n# Rules\n");
    std::fs::write(&path, format!("{prose}\n{}", instructions_text())).unwrap();
    write_instructions(&root, "AGENTS.md").unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    assert_eq!(text, format!("{prose}\n{}", instructions_text()));
}

/// `CLAUDE.md` -> `AGENTS.md` stays a link, and nothing else is left behind.
#[test]
fn a_symlinked_instructions_file_is_written_through() {
    let root = crate::util::TempRoot::new("instr-link");
    std::fs::write(root.join("AGENTS.md"), "# Rules\n").unwrap();
    std::os::unix::fs::symlink("AGENTS.md", root.join("CLAUDE.md")).unwrap();
    write_instructions(&root, "CLAUDE.md").unwrap();
    assert!(root.join("CLAUDE.md").is_symlink());
    let text = std::fs::read_to_string(root.join("AGENTS.md")).unwrap();
    assert!(text.starts_with("# Rules\n\n<!-- mx:begin -->"), "{text}");
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 2);
}
