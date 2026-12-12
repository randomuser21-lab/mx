use super::*;
use crate::harness::builtins::omp::{
    extension_fingerprint, omp_extension_body, omp_extension_rule_body,
};

fn brief_for(policy: &crate::policy::ToolPolicy) -> String {
    let vars = crate::config::Vars {
        name: "n",
        task: "t",
        dir: "/tmp",
        session: "mx-n",
        orchestrator: "main",
        parent: "",
        root: "/tmp",
        brief: "",
        mcp_args: &[],
        home: "",
        uid: "",
        runtime: "",
        objective: "",
        objective_text: "",
        model: "",
    };
    crate::config::brief(&vars, policy)
}

#[test]
fn enabled_tools_block_matches_the_shared_list() {
    let block = enabled_tools_toml(&crate::policy::ToolPolicy::all());
    let expected = TOOL_NAMES
        .iter()
        .copied()
        .chain(std::iter::once(FEEDBACK_TOOL))
        .map(|name| format!("\"{name}\""))
        .collect::<Vec<_>>()
        .join(",");
    assert_eq!(block, format!("[{expected}]"));
    assert!(!block.contains("back_to_orchestrator"));
}

#[test]
fn enabled_tools_follows_a_restricted_policy() {
    let policy = crate::policy::ToolPolicy::parse("parent-only").unwrap();
    assert_eq!(
        enabled_tools_toml(&policy),
        "[\"message_parent\",\"report_feedback\"]"
    );
}

#[test]
fn instructions_name_every_advertised_tool() {
    assert_eq!(tool_names_missing_from_instructions(), Vec::<&str>::new());
    assert!(prompt_note().contains("wait_workers"));
}

/// A restricted worker must not read an inventory it cannot call: the brief
/// is rendered against the worker's own policy, because naming a tool every
/// call refuses is what makes a model keep retrying a hidden one.
#[test]
fn the_brief_names_only_the_tools_the_worker_may_call() {
    let parent_only = brief_for(&crate::policy::ToolPolicy::parse("parent-only").unwrap());
    assert!(parent_only.contains("`message_parent("), "{parent_only}");
    assert!(parent_only.contains(FEEDBACK_TOOL), "{parent_only}");
    for hidden in crate::mcpconfig::TOOL_NAMES {
        if *hidden == "message_parent" {
            continue;
        }
        assert!(
            !parent_only.contains(hidden),
            "parent-only brief mentions {hidden}"
        );
    }
    // And it drops the CLI form the gate refuses.
    assert!(
        !parent_only.contains("mx worker spawn --name"),
        "{parent_only}"
    );
    // The unrestricted brief is the canonical one, unchanged.
    let all = brief_for(&crate::policy::ToolPolicy::all());
    for tool in crate::mcpconfig::TOOL_NAMES
        .iter()
        .copied()
        .chain(std::iter::once(FEEDBACK_TOOL))
    {
        assert!(all.contains(tool), "the unrestricted brief omits {tool}");
    }
    // An empty allowlist still renders the lead-in and the always-on tool,
    // never a colon with nothing after it.
    let none = brief_for(&crate::policy::ToolPolicy::from_names(Vec::<String>::new()));
    assert!(none.contains("like the harness's own tools:"), "{none}");
    assert!(none.contains(FEEDBACK_TOOL), "{none}");
    assert!(!none.contains("`spawn_worker("), "{none}");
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

/// Every advertised tool has a prompt entry, in the same order: a tool
/// added to `TOOL_NAMES` without one would be callable and undocumented.
#[test]
fn every_tool_has_a_prompt_entry_in_order() {
    let names: Vec<&str> = TOOL_DOCS.iter().map(|(name, _)| *name).collect();
    assert_eq!(names, TOOL_NAMES.to_vec());
    for (name, doc) in TOOL_DOCS {
        assert!(doc.starts_with('`'), "{name} entry must open with its call");
        assert!(doc.contains(name), "{name} entry must name the tool");
    }
    assert!(
        !TOOL_DOCS.iter().any(|(name, _)| *name == FEEDBACK_TOOL),
        "report_feedback is rendered separately"
    );
}

/// The `TOOL_DOCS` call signature must list exactly the served inputSchema
/// properties: a param added to a schema (or a doc) without the other is the
/// drift that hid `model`/`list_models` from a surface before.
#[test]
fn tool_docs_signatures_match_the_served_schema() {
    use crate::registry::Json;
    fn get<'a>(obj: &'a [(String, Json)], key: &str) -> Option<&'a Json> {
        obj.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }
    let list = Json::parse(&crate::mcp::all_tools_json_for_tests()).unwrap();
    let tools = match get(list.as_object().unwrap(), "tools") {
        Some(Json::Array(items)) => items,
        other => panic!("tools is not an array: {other:?}"),
    };
    for (name, doc) in TOOL_DOCS {
        let open = doc.find('(').unwrap();
        let close = open + 1 + doc[open + 1..].find(')').unwrap();
        let doc_params: Vec<String> = doc[open + 1..close]
            .split(',')
            .map(|p| p.split('?').next().unwrap().trim().trim_end_matches("[]").trim().to_string())
            .filter(|p| !p.is_empty())
            .collect();
        let t = tools
            .iter()
            .find(|t| get(t.as_object().unwrap(), "name").and_then(Json::as_str) == Some(name))
            .unwrap();
        let schema = get(t.as_object().unwrap(), "inputSchema").unwrap().as_object().unwrap();
        let schema_params: Vec<String> = match get(schema, "properties") {
            Some(Json::Object(props)) => props.iter().map(|(k, _)| k.clone()).collect(),
            _ => Vec::new(),
        };
        assert_eq!(
            doc_params.len(),
            schema_params.len(),
            "{name}: doc {doc_params:?} vs schema {schema_params:?}"
        );
        for p in &doc_params {
            assert!(
                schema_params.contains(p),
                "{name}: doc param `{p}` not in schema {schema_params:?}"
            );
        }
    }
}

/// Codex takes the note as a one-line `developer_instructions = "..."` TOML
/// value and `toml_string` does not escape newlines, so a line break would
/// write a config Codex refuses to parse.
#[test]
fn codex_note_stays_on_one_line() {
    let note = prompt_note();
    assert!(!note.contains('\n'), "{note}");
    assert!(!note.contains('\r'), "{note}");
}

/// The decision rule is the one thing every surface must state identically:
/// the brief, the Codex note, the MCP `spawn_worker` description and the
/// rule injected into the OMP extension. Wording them separately is what
/// let them contradict each other.
#[test]
fn every_surface_states_the_same_rule() {
    // Lists keep their wrapping and bullet markers; single-line surfaces
    // flatten them. Compare the flattened form of each.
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
    let rule = capability_rule_paragraph();
    let vars = crate::config::Vars {
        name: "n",
        task: "t",
        dir: "/tmp",
        session: "mx-n",
        orchestrator: "main",
        parent: "",
        root: "/tmp",
        brief: "",
        mcp_args: &[],
        home: "",
        uid: "",
        runtime: "",
        objective: "",
        objective_text: "",
        model: "",
    };
    for (surface, text) in [
        (
            "brief",
            crate::config::brief(&vars, &crate::policy::ToolPolicy::all()),
        ),
        ("codex note", prompt_note()),
        (
            "spawn_worker description",
            crate::mcp::spawn_worker_description(),
        ),
        ("omp extension", omp_extension_body("mx")),
        ("project block", instructions_body()),
    ] {
        assert!(
            flatten(&text).contains(&rule),
            "{surface} does not state the canonical rule"
        );
    }
    // And the parts are disjoint: the CLI form must not appear inside the
    // rule, or a single-line surface would carry shell syntax it cannot use.
    assert!(!rule.contains("mx worker spawn"), "{rule}");
    assert!(
        !rule.contains("mx worker --help"),
        "the rule must state the decision, not point at the help pages: {rule}"
    );
    // The retired wording said the opposite of the rule ("built-in subagents
    // remain available" without a criterion). `contains(&rule)` cannot
    // notice a surface that states both, so ban the old sentences outright.
    for (surface, text) in [
        (
            "brief",
            crate::config::brief(&vars, &crate::policy::ToolPolicy::all()),
        ),
        ("codex note", prompt_note()),
        (
            "spawn_worker description",
            crate::mcp::spawn_worker_description(),
        ),
        ("omp extension", omp_extension_body("mx")),
        ("project block", instructions_body()),
    ] {
        for retired in [
            "built-in subagents",
            "Built-in subagents",
            "still work normally",
            "Complements built-in subagents",
            "shares your context",
            "describe when to use one",
        ] {
            assert!(
                !text.contains(retired),
                "{surface} still carries the retired wording `{retired}`"
            );
        }
    }
}

/// The project's own copies are generated from this module. Without these
/// guards a wording change updates the Rust source and silently leaves the
/// committed `AGENTS.md` block and `.omp/extensions/mx-omp.ts` stating the
/// old rule, which is exactly the drift this consolidation removes.
#[test]
fn tracked_generated_files_match_their_source() {
    let tracked = include_str!("../../../.omp/extensions/mx-omp.ts");
    // The tracked copy is generated WITH the rule and WITHOUT the binary
    // path: it must state the rule a model reads while deciding, and an
    // absolute path would make every spawn rewrite a tracked file.
    let expected = format!("{}\n{}", extension_fingerprint(), omp_extension_rule_body());
    assert_eq!(
        tracked, expected,
        "run `mx install omp` in a scratch root; keep the header line, restore \
             __MX_BIN__, and leave the injected rule in place"
    );
    assert!(
        include_str!("../../../AGENTS.md").contains(&instructions_text()),
        "regenerate the <!-- mx:begin --> block in AGENTS.md (mx install <harness>)"
    );
}

#[test]
fn codex_timeout_outlives_wait_workers() {
    const _: () = assert!(TOOL_TIMEOUT_SEC > WAIT_WORKERS_MAX_SEC);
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
    assert!(text.contains("spawn_worker"));
    assert!(text.contains("wait_workers"));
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