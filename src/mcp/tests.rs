//! Tests for the MCP server: wire format, tool schemas and handlers.
use super::format::worker_text;
use super::io::read_line;
use super::*;

#[test]
fn tools_list_is_valid_json() {
    let v = Value::parse(&tools_json(&crate::policy::ToolPolicy::all())).unwrap();
    assert!(v.as_object().is_some());
    // The stdio framing is line-delimited: an embedded newline breaks
    // every real MCP client, even though the payload itself is valid.
    assert!(!tools_json(&crate::policy::ToolPolicy::all()).contains('\n'));
}

fn tool<'a>(list: &'a Value, name: &str) -> &'a Value {
    let tools = match obj_get(list.as_object().unwrap(), "tools").unwrap() {
        Value::Array(items) => items,
        other => panic!("tools is not an array: {other:?}"),
    };
    tools
        .iter()
        .find(|tool| {
            obj_get(tool.as_object().unwrap(), "name").and_then(Value::as_str) == Some(name)
        })
        .unwrap_or_else(|| panic!("missing tool {name}"))
}

fn schema<'a>(list: &'a Value, name: &str) -> &'a Value {
    obj_get(tool(list, name).as_object().unwrap(), "inputSchema").unwrap()
}

#[test]
fn every_tool_carries_behaviour_annotations() {
    // MCP clients use these hints for auto-approval and confirmations. A missing
    // readOnlyHint defaults to false (wrong for read-only tools) and a missing
    // destructiveHint defaults to true, so pin the full tuple per tool: a flipped
    // hint must fail here, not ship silently.
    // (readOnly, destructive, idempotent, openWorld)
    let expected: &[(&str, bool, bool, bool, bool)] = &[
        ("spawn_worker", false, true, false, true),
        ("spawn_team", false, true, false, true),
        ("wait_workers", true, false, true, false),
        ("list_workers", true, false, true, false),
        ("list_models", true, false, true, true),
        ("read_worker", true, false, true, false),
        ("message_worker", false, true, false, true),
        ("message_parent", false, true, false, true),
        ("message_children", false, true, false, true),
        ("message_objective", false, true, false, true),
        ("set_worker_status", false, true, true, false),
        ("report_feedback", false, false, false, false),
    ];
    let list = Value::parse(&tools_json(&crate::policy::ToolPolicy::all())).unwrap();
    let tools = match obj_get(list.as_object().unwrap(), "tools").unwrap() {
        Value::Array(items) => items,
        other => panic!("tools is not an array: {other:?}"),
    };
    for (name, ro, de, idem, ow) in expected {
        let t = tool(&list, name);
        let ann = obj_get(t.as_object().unwrap(), "annotations")
            .and_then(Value::as_object)
            .unwrap_or_else(|| panic!("tool {name} has no annotations"));
        let get = |k: &str| {
            ann.iter()
                .find(|(key, _)| key == k)
                .and_then(|(_, v)| v.as_bool())
        };
        assert_eq!(get("readOnlyHint"), Some(*ro), "{name} readOnlyHint");
        assert_eq!(get("destructiveHint"), Some(*de), "{name} destructiveHint");
        assert_eq!(get("idempotentHint"), Some(*idem), "{name} idempotentHint");
        assert_eq!(get("openWorldHint"), Some(*ow), "{name} openWorldHint");
        // Every tool advertised must be in the table (no unpinned tool).
        assert!(
            tools.len() == expected.len(),
            "tool count drifted: {} vs {}",
            tools.len(),
            expected.len()
        );
    }
}

#[test]
fn tools_list_matches_the_shared_tool_names() {
    let list = Value::parse(&tools_json(&crate::policy::ToolPolicy::all())).unwrap();
    let tools = match obj_get(list.as_object().unwrap(), "tools").unwrap() {
        Value::Array(items) => items,
        other => panic!("tools is not an array: {other:?}"),
    };
    let names: Vec<&str> = tools
        .iter()
        .map(|tool| {
            obj_get(tool.as_object().unwrap(), "name")
                .and_then(Value::as_str)
                .unwrap()
        })
        .collect();
    let mut expected = crate::mcpconfig::TOOL_NAMES.to_vec();
    expected.push(crate::mcpconfig::FEEDBACK_TOOL);
    assert_eq!(names, expected);
    assert!(!names.contains(&"back_to_orchestrator"));
}

#[test]
fn explicit_tool_spec_pairs_serve_each_tool_under_its_own_name() {
    // The `(name, spec)` pairs in schema.rs are explicit, not parsed back
    // out of the JSON: a policy allowing exactly one TOOL_NAMES entry must
    // serve that tool's own spec (the `"name"` inside it) plus the always-on
    // feedback tool. A swapped, duplicated or missing pair would serve a
    // neighbour's spec under this name, or drop this tool entirely.
    for name in crate::mcpconfig::TOOL_NAMES {
        let policy = crate::policy::ToolPolicy::parse(name).unwrap();
        let list = Value::parse(&tools_json(&policy)).unwrap();
        let tools = match obj_get(list.as_object().unwrap(), "tools").unwrap() {
            Value::Array(items) => items,
            other => panic!("tools is not an array: {other:?}"),
        };
        let names: Vec<&str> = tools
            .iter()
            .map(|tool| {
                obj_get(tool.as_object().unwrap(), "name")
                    .and_then(Value::as_str)
                    .unwrap()
            })
            .collect();
        assert_eq!(
            names,
            [*name, crate::mcpconfig::FEEDBACK_TOOL],
            "policy {name}"
        );
    }
}

#[test]
fn list_models_schema_and_omp_extension_keep_parity() {
    // MCP side: `harness` is the only input and it is optional (omit it for
    // general.default_harness), with the JSON result the CLI spells out.
    let list = Value::parse(&tools_json(&crate::policy::ToolPolicy::all())).unwrap();
    let input = schema(&list, "list_models").as_object().unwrap();
    let props = obj_get(input, "properties").and_then(Value::as_object).unwrap();
    let prop_names: Vec<&str> = props.iter().map(|(key, _)| key.as_str()).collect();
    assert_eq!(prop_names, ["harness"]);
    if let Some(required) = obj_get(input, "required") {
        let required: Vec<&str> = match required {
            Value::Array(items) => items.iter().map(|v| v.as_str().unwrap()).collect(),
            other => panic!("required is not an array: {other:?}"),
        };
        assert!(!required.contains(&"harness"), "harness must stay optional");
    }
    let output_props = obj_get(
        tool(&list, "list_models").as_object().unwrap(),
        "outputSchema",
    )
    .and_then(Value::as_object)
    .and_then(|out| obj_get(out, "properties"))
    .and_then(Value::as_object)
    .unwrap();
    let mut output_names: Vec<&str> =
        output_props.iter().map(|(key, _)| key.as_str()).collect();
    output_names.sort_unstable();
    assert_eq!(output_names, ["harness", "models"]);

    // OMP side: the native extension registers the same tool, with the same
    // optional harness, as a read through the parent CLI (`mx models
    // --json`, via runMx like every other tool in the template) rather than
    // a second implementation. A harness that is blank or looks like a flag
    // is refused before it reaches that CLI.
    let source = include_str!("../../tools/mx-omp.ts");
    let declaration = source
        .split("name: \"list_models\"")
        .nth(1)
        .expect("OMP extension has no list_models tool");
    let segment = declaration.split("registerTool({").next().unwrap();
    assert!(segment.contains(".optional()"), "OMP harness must be optional");
    assert!(
        segment.contains("\"models\", \"--json\""),
        "OMP list_models must ask the parent CLI for `mx models --json`"
    );
    assert!(segment.contains("runMx"), "OMP list_models must use runMx");
    assert!(
        segment.contains("approval: \"read\""),
        "OMP list_models is read-only"
    );
    assert!(
        segment.contains("startsWith(\"-\")"),
        "OMP list_models must reject a flag-shaped harness"
    );
}

#[test]
fn feedback_tool_is_advertised_under_every_policy() {
    for spec in ["all", "parent-only", "none"] {
        let list = Value::parse(&tools_json(
            &crate::policy::ToolPolicy::parse(spec).unwrap(),
        ))
        .unwrap();
        // `tool()` panics when the name is missing: that is the assertion.
        let _ = tool(&list, crate::mcpconfig::FEEDBACK_TOOL);
        let props = obj_get(
            schema(&list, crate::mcpconfig::FEEDBACK_TOOL)
                .as_object()
                .unwrap(),
            "properties",
        )
        .unwrap();
        for key in ["feedback", "context"] {
            assert!(
                obj_get(props.as_object().unwrap(), key).is_some(),
                "report_feedback schema lacks `{key}` under {spec}"
            );
        }
    }
}

#[test]
fn tool_schemas_match_the_arguments_they_accept() {
    let list = Value::parse(&tools_json(&crate::policy::ToolPolicy::all())).unwrap();
    // Every argument the dispatcher reads must be declared: a schema that
    // hid mx_tools told agents the feature did not exist.
    let spawn = schema(&list, "spawn_worker").as_object().unwrap();
    let props = obj_get(spawn, "properties").unwrap();
    for key in [
        "name",
        "task",
        "harness",
        "directory",
        "mx_tools",
        "objective",
    ] {
        assert!(
            obj_get(props.as_object().unwrap(), key).is_some(),
            "spawn_worker schema lacks `{key}`"
        );
    }
    let status = obj_get(
        schema(&list, "set_worker_status").as_object().unwrap(),
        "properties",
    )
    .and_then(Value::as_object)
    .and_then(|p| obj_get(p, "status"))
    .and_then(Value::as_object)
    .unwrap();
    let values = match obj_get(status, "enum").unwrap() {
        Value::Array(items) => items,
        other => panic!("enum is not an array: {other:?}"),
    }
    .iter()
    .map(|v| v.as_str().unwrap())
    .collect::<Vec<_>>();
    assert_eq!(values, WORKER_STATUSES);
    // `killed` is the record of a closed session, not a writable label.
    assert!(!values.contains(&"killed"));

    let timeout = obj_get(
        schema(&list, "wait_workers").as_object().unwrap(),
        "properties",
    )
    .and_then(Value::as_object)
    .and_then(|p| obj_get(p, "timeout_seconds"))
    .and_then(Value::as_object)
    .unwrap();
    assert_eq!(
        obj_get(timeout, "type").and_then(Value::as_str),
        Some("integer")
    );
    assert_eq!(
        obj_get(timeout, "maximum").and_then(Value::as_u64),
        Some(crate::mcpconfig::WAIT_WORKERS_MAX_SEC)
    );
    for key in ["objective", "parent", "idle_settle"] {
        assert!(
            obj_get(
                obj_get(
                    schema(&list, "wait_workers").as_object().unwrap(),
                    "properties"
                )
                .and_then(Value::as_object)
                .unwrap(),
                key
            )
            .is_some(),
            "wait_workers schema lacks `{key}`"
        );
    }
    let team_props = obj_get(
        schema(&list, "spawn_team").as_object().unwrap(),
        "properties",
    )
    .and_then(Value::as_object)
    .unwrap();
    for key in [
        "objective",
        "directory",
        "mx_tools",
        "harness",
        "max_in_flight",
        "memory_budget_mb",
        "stream_timeout_secs",
        "workers",
    ] {
        assert!(
            obj_get(team_props, key).is_some(),
            "spawn_team schema lacks `{key}`"
        );
    }
    let read_props = obj_get(
        schema(&list, "read_worker").as_object().unwrap(),
        "properties",
    )
    .and_then(Value::as_object)
    .unwrap();
    for key in ["name", "inbox", "since", "messages"] {
        assert!(
            obj_get(read_props, key).is_some(),
            "read_worker schema lacks `{key}`"
        );
    }
    // Strict equality (T9): for every served tool the schema's properties
    // are exactly the allowed-args table the runtime gate enforces — no
    // advertised property the gate would reject, no gate entry the schema
    // hides — and `spawn_team`'s member items obey the same rule.
    for name in [
        "spawn_worker",
        "spawn_team",
        "wait_workers",
        "list_workers",
        "list_models",
        "read_worker",
        "message_worker",
        "message_parent",
        "message_children",
        "message_objective",
        "set_worker_status",
        "report_feedback",
    ] {
        let props = obj_get(schema(&list, name).as_object().unwrap(), "properties")
            .and_then(Value::as_object)
            .unwrap_or_else(|| panic!("{name} schema has no properties object"));
        let mut prop_names: Vec<&str> = props.iter().map(|(key, _)| key.as_str()).collect();
        prop_names.sort_unstable();
        let mut allowed_names: Vec<&str> = super::args::allowed_args(name)
            .unwrap_or_else(|| panic!("{name} has no allowed-args entry"))
            .to_vec();
        allowed_names.sort_unstable();
        assert_eq!(
            prop_names, allowed_names,
            "{name} schema properties drifted from the allowed-args table"
        );
    }
    let workers_prop = obj_get(
        schema(&list, "spawn_team").as_object().unwrap(),
        "properties",
    )
    .and_then(Value::as_object)
    .and_then(|props| obj_get(props, "workers"))
    .and_then(Value::as_object)
    .unwrap();
    let member_props = obj_get(workers_prop, "items")
        .and_then(Value::as_object)
        .and_then(|items| obj_get(items, "properties"))
        .and_then(Value::as_object)
        .unwrap_or_else(|| panic!("spawn_team workers items have no properties object"));
    let mut member_names: Vec<&str> = member_props.iter().map(|(key, _)| key.as_str()).collect();
    member_names.sort_unstable();
    let mut member_allowed: Vec<&str> = super::args::SPAWN_TEAM_MEMBER_ARGS.to_vec();
    member_allowed.sort_unstable();
    assert_eq!(
        member_names, member_allowed,
        "spawn_team member schema drifted from the allowed-args table"
    );
}

#[test]
fn initializes_and_lists_tools() {
    let cfg = Config::default();
    let mut server = Server::new(PathBuf::from("/tmp"), cfg, Tmux::default());
    // Server::new reads MX_AGENT/MX_TOOLS from the process environment,
    // so a test run from inside an mx worker would inherit a restricted
    // policy. Pin it here instead of relying on a scrubbed shell.
    server.policy = crate::policy::ToolPolicy::all();
    let init = server
        .handle_line(
            Value::parse("{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{}}")
                .ok(),
        )
        .unwrap();
    assert!(init.contains("serverInfo"));
    let list = server
        .handle_line(Value::parse("{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\"}").ok())
        .unwrap();
    assert!(list.contains("spawn_worker"));
    assert!(server
        .handle_line(
            Value::parse("{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}").ok()
        )
        .is_none());
}

#[test]
fn initialize_negotiates_the_protocol_and_adds_instructions() {
    let mut server = Server::new(PathBuf::from("/tmp"), Config::default(), Tmux::default());
    server.policy = crate::policy::ToolPolicy::all();
    for version in PROTOCOL_VERSIONS {
        let request = format!(
                "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{{\"protocolVersion\":\"{version}\"}}}}"
            );
        let response = server.handle_line(Value::parse(&request).ok()).unwrap();
        assert!(response.contains(&format!("\"protocolVersion\":\"{version}\"")));
        assert!(response.contains("\"instructions\":"));
        assert!(response.contains("spawn_worker"));
        assert!(response.contains("wait_workers"));
        assert!(!response.contains("<!-- mx:"));
        // Line-delimited framing: one response, one line, whatever the
        // instructions say.
        assert!(!response.contains('\n'), "{}", response);
        let parsed = Value::parse(&response).unwrap();
        let result = obj_get(parsed.as_object().unwrap(), "result").unwrap();
        let instructions = obj_get(result.as_object().unwrap(), "instructions")
            .and_then(Value::as_str)
            .unwrap();
        assert!(instructions.contains("spawn_worker"), "{}", instructions);
    }
    let unknown = server
            .handle_line(Value::parse("{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"initialize\",\"params\":{\"protocolVersion\":\"1999-01-01\"}}",).ok())
            .unwrap();
    assert!(unknown.contains(&format!(
        "\"protocolVersion\":\"{LATEST_PROTOCOL_VERSION}\""
    )));
}

#[test]
fn instructions_name_exactly_the_tools_the_policy_allows() {
    // The tool a model cannot see must not be named: `tools/list` serves
    // the allowed subset, and every call to a hidden tool is refused.
    for (spec, expected) in [
            ("parent-only", "This worker may call only these mx tools: message_parent, report_feedback."),
            ("none", "This worker may call only these mx tools: report_feedback."),
            (
                // Canonical `TOOL_NAMES` order, not the order the flag listed.
                "message_parent,read_worker",
                "This worker may call only these mx tools: read_worker, message_parent, report_feedback.",
            ),
            (
                // The narrowed form is what the record and `MX_TOOLS` carry,
                // so it is what the model must be told.
                "set_worker_status:self",
                "This worker may call only these mx tools: set_worker_status:self, report_feedback.",
            ),
            (
                // `navigate` is a CLI policy name, not an MCP tool; the
                // feedback box is advertised even for an empty allowlist.
                "navigate",
                "This worker may call only these mx tools: report_feedback.",
            ),
        ] {
            let mut server = Server::new(PathBuf::from("/tmp"), Config::default(), Tmux::default());
            server.policy = crate::policy::ToolPolicy::parse(spec).unwrap();
            let response = server
                .handle_line(Value::parse("{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{}}").ok())
                .unwrap();
            let parsed = Value::parse(&response).unwrap();
            let result = obj_get(parsed.as_object().unwrap(), "result").unwrap();
            let instructions = obj_get(result.as_object().unwrap(), "instructions")
                .and_then(Value::as_str)
                .unwrap();
            assert_eq!(instructions, expected, "policy {spec}");
            assert!(!instructions.contains("spawn_worker"), "policy {spec}");
        }
}

#[test]
fn structurally_invalid_tools_call_is_invalid_params() {
    let mut server = Server::new(PathBuf::from("/tmp"), Config::default(), Tmux::default());
    for params in [
        r#""params":{}"#,
        r#""params":{"name":7}"#,
        r#""params":{"name":""}"#,
        r#""params":{"name":"list_workers","arguments":[]}"#,
    ] {
        let request = format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",{params}}}"
        );
        let response = server.handle_line(Value::parse(&request).ok()).unwrap();
        assert!(
            response.contains("\"error\":{\"code\":-32602"),
            "{request} -> {response}"
        );
    }
}

#[test]
fn tool_business_errors_stay_is_error_results() {
    let root = crate::util::TempRoot::new("mcpbad");
    std::fs::create_dir_all(root.join(".mx/workers")).unwrap();
    let mut server = Server::new(root.clone(), Config::default(), Tmux::default());
    let response = server
            .handle_line(Value::parse("{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"set_worker_status\",\"arguments\":{\"name\":\"nobody\",\"status\":\"running\"}}}",).ok())
            .unwrap();
    assert!(response.contains("\"isError\":true"), "{}", response);
    assert!(!response.contains("\"error\":"));
}

#[test]
fn message_children_rejects_a_huge_depth() {
    let root = crate::util::TempRoot::new("mcpdepth");
    std::fs::create_dir_all(root.join(".mx/workers")).unwrap();
    let mut server = Server {
        policy: crate::policy::ToolPolicy::all(),
        root: root.clone(),
        cfg: Config::default(),
        tmux: Tmux::default(),
        caller: crate::worker::Caller::Orchestrator,
        agent: "orchestrator".to_string(),
        parent: String::new(),
    };
    server.policy = crate::policy::ToolPolicy::all();
    let response = server
        .handle_line(Value::parse("{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"message_children\",\"arguments\":{\"message\":\"hi\",\"depth\":33}}}",).ok())
        .unwrap();
    assert!(response.contains("\"isError\":true"), "{response}");
    assert!(response.contains("at most 32"), "{response}");
}

#[test]
fn message_parent_refuses_a_self_parent() {
    let root = crate::util::TempRoot::new("mcpparent");
    std::fs::create_dir_all(root.join(".mx/workers")).unwrap();
    let mut server = Server {
        policy: crate::policy::ToolPolicy::all(),
        root: root.clone(),
        cfg: Config::default(),
        tmux: Tmux::default(),
        caller: crate::worker::Caller::Worker {
            name: "self".to_string(),
            via: crate::worker::CallerVia::Pane,
        },
        agent: "self".to_string(),
        parent: "self".to_string(),
    };
    server.policy = crate::policy::ToolPolicy::all();
    let response = server
        .handle_line(Value::parse("{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"message_parent\",\"arguments\":{\"message\":\"hi\"}}}",).ok())
        .unwrap();
    assert!(response.contains("\"isError\":true"), "{response}");
    assert!(response.contains("no distinct parent"), "{response}");
}

#[test]
fn tool_success_envelope_matches_the_three_step_bytes() {
    // The envelope is now assembled in one buffer instead of three, so the
    // bytes are the only contract left. Pin them literally: a key-order or
    // spacing slip must fail here, not in a client. The expected strings
    // are `success(id, &tool_result(text, is_error))` for the same inputs.
    assert_eq!(
        tool_success(&Value::Number("1".to_string()), "hello", false),
        r#"{"jsonrpc":"2.0","id":1,"result":{"content":[{"type":"text","text":"hello"}],"isError":false}}"#
    );
    assert_eq!(
        tool_success(
            &Value::Number("1".to_string()),
            "line1\nline2\t\"q\"\\",
            true
        ),
        r#"{"jsonrpc":"2.0","id":1,"result":{"content":[{"type":"text","text":"line1\nline2\t\"q\"\\"}],"isError":true}}"#
    );
    assert_eq!(
        tool_success(&Value::Null, "", false),
        r#"{"jsonrpc":"2.0","id":null,"result":{"content":[{"type":"text","text":""}],"isError":false}}"#
    );
    assert_eq!(
        tool_success(&Value::String("abc".to_string()), "é\u{9b} x", true),
        r#"{"jsonrpc":"2.0","id":"abc","result":{"content":[{"type":"text","text":"é\u009b x"}],"isError":true}}"#
    );
}

#[test]
fn tool_success_structured_envelope_matches_the_bytes() {
    // The structured envelope is assembled in one buffer too, so pin its bytes:
    // a key-order or spacing slip must fail here. `structured` is raw JSON.
    assert_eq!(
        tool_success_structured(
            &Value::Number("1".to_string()),
            "hello",
            "{\"a\":1}",
            false
        ),
        r#"{"jsonrpc":"2.0","id":1,"result":{"content":[{"type":"text","text":"hello"}],"structuredContent":{"a":1},"isError":false}}"#
    );
    assert_eq!(
        tool_success_structured(&Value::Null, "", "[1,2]", true),
        r#"{"jsonrpc":"2.0","id":null,"result":{"content":[{"type":"text","text":""}],"structuredContent":[1,2],"isError":true}}"#
    );
}

#[test]
fn list_workers_returns_parseable_json() {
    let root = crate::util::TempRoot::new("mcplist");
    std::fs::create_dir_all(root.join(".mx/workers")).unwrap();
    let cfg = Config::default();
    let mut server = Server::new(root.clone(), cfg, Tmux::default());
    // Same reason as `initializes_and_lists_tools`: the ambient MX_TOOLS
    // of a worker running the test suite must not hide the tool.
    server.policy = crate::policy::ToolPolicy::all();
    let response = server
            .handle_line(Value::parse("{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"tools/call\",\"params\":{\"name\":\"list_workers\",\"arguments\":{}}}",).ok())
            .unwrap();
    assert!(Value::parse(&response).is_ok());
    assert!(response.contains("calling_agent"));
}

#[test]
fn data_tools_declare_output_schema_and_required() {
    let list = Value::parse(&tools_json(&crate::policy::ToolPolicy::all())).unwrap();
    let tools = match obj_get(list.as_object().unwrap(), "tools").unwrap() {
        Value::Array(items) => items,
        other => panic!("tools is not an array: {other:?}"),
    };
    for t in tools {
        let name = obj_get(t.as_object().unwrap(), "name")
            .and_then(Value::as_str)
            .unwrap();
        let schema = obj_get(t.as_object().unwrap(), "inputSchema")
            .unwrap()
            .as_object()
            .unwrap();
        if let Some(req) = obj_get(schema, "required") {
            assert!(
                matches!(req, Value::Array(a) if !a.is_empty()),
                "{name} has an empty required array"
            );
        }
    }
    for name in ["list_workers", "list_models", "spawn_team", "read_worker"] {
        let t = tools
            .iter()
            .find(|t| {
                obj_get(t.as_object().unwrap(), "name").and_then(Value::as_str) == Some(name)
            })
            .unwrap();
        assert!(
            obj_get(t.as_object().unwrap(), "outputSchema").is_some(),
            "{name} is missing outputSchema"
        );
    }
}

#[test]
fn data_tools_return_structured_content() {
    // C1: the JSON data tools attach their JSON as structuredContent (raw,
    // not a quoted string) while keeping the text block for old clients.
    let root = crate::util::TempRoot::new("mcpstruct");
    std::fs::create_dir_all(root.join(".mx/workers")).unwrap();
    let mut server = Server::new(root.clone(), Config::default(), Tmux::default());
    server.policy = crate::policy::ToolPolicy::all();
    let response = server
        .handle_line(Value::parse("{\"jsonrpc\":\"2.0\",\"id\":5,\"method\":\"tools/call\",\"params\":{\"name\":\"list_workers\",\"arguments\":{}}}",).ok())
        .unwrap();
    assert!(response.contains("\"structuredContent\":"), "{response}");
    assert!(response.contains("\"count\":0"), "{response}");
    let v = Value::parse(&response).unwrap();
    let result = obj_get(v.as_object().unwrap(), "result").unwrap();
    let sc = obj_get(result.as_object().unwrap(), "structuredContent").unwrap();
    assert!(
        sc.as_object().is_some(),
        "structuredContent must be raw JSON: {response}"
    );
    // The text block is still present for old clients.
    let content = obj_get(result.as_object().unwrap(), "content").unwrap();
    assert!(
        matches!(content, Value::Array(a) if !a.is_empty()),
        "text content block missing: {response}"
    );
}

#[test]
fn restricted_policy_filters_tools_and_explains_the_policy() {
    let mut server = Server::new(PathBuf::from("/tmp"), Config::default(), Tmux::default());
    server.policy = crate::policy::ToolPolicy::parse("message_parent").unwrap();
    let list = server
        .handle_line(Value::parse("{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\"}").ok())
        .unwrap();
    assert!(list.contains("message_parent"), "{list}");
    assert!(!list.contains("spawn_worker"), "{list}");
    let init = server
        .handle_line(
            Value::parse("{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"initialize\",\"params\":{}}")
                .ok(),
        )
        .unwrap();
    assert!(
        init.contains("may call only these mx tools: message_parent"),
        "{init}"
    );
}

#[test]
fn denied_status_write_redirects_to_submit_result() {
    let mut server = Server::new(PathBuf::from("/tmp"), Config::default(), Tmux::default());
    server.policy = crate::policy::ToolPolicy::parse("parent-only").unwrap();
    let refused = server
            .handle_line(Value::parse("{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"set_worker_status\",\"arguments\":{\"name\":\"child\",\"status\":\"done\"}}}",).ok())
            .unwrap();
    assert!(
        refused.contains("not available to this worker"),
        "{refused}"
    );
    assert!(refused.contains("mx worker submit-result"), "{refused}");
    // A policy that holds the tool gets no redirect: `mx worker status
    // done` works for it, and the plain denial stays unchanged.
    server.policy = crate::policy::ToolPolicy::parse("set_worker_status:self").unwrap();
    let allowed = server
            .handle_line(Value::parse("{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{\"name\":\"set_worker_status\",\"arguments\":{\"name\":\"other\",\"status\":\"done\"}}}",).ok())
            .unwrap();
    assert!(!allowed.contains("submit-result"), "{allowed}");
    // Another denied tool gets the allowlist instead of the status
    // redirect: `list_workers` is not a way to end, so the hint names what
    // the policy does allow.
    server.policy = crate::policy::ToolPolicy::parse("parent-only").unwrap();
    let listed = server
            .handle_line(Value::parse("{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"tools/call\",\"params\":{\"name\":\"list_workers\",\"arguments\":{}}}",).ok())
            .unwrap();
    assert!(listed.contains("allowed: message_parent"), "{listed}");
    assert!(!listed.contains("mx worker status done"), "{listed}");
}

#[test]
fn read_line_caps_length_and_strips_newline() {
    // A normal line comes back without its terminator, like `lines()`.
    let mut input = std::io::BufReader::new(&b"one\ntwo\r\n"[..]);
    assert_eq!(
        read_line(&mut input, 1024).unwrap(),
        Some("one".to_string())
    );
    assert_eq!(
        read_line(&mut input, 1024).unwrap(),
        Some("two".to_string())
    );
    assert_eq!(read_line(&mut input, 1024).unwrap(), None);

    // A final line with no trailing newline is still a line.
    let mut input = std::io::BufReader::new(&b"tail"[..]);
    assert_eq!(
        read_line(&mut input, 1024).unwrap(),
        Some("tail".to_string())
    );
    assert_eq!(read_line(&mut input, 1024).unwrap(), None);

    // A line longer than the cap is refused instead of growing without end.
    let mut input = std::io::BufReader::new(&b"0123456789\n"[..]);
    assert!(read_line(&mut input, 4).is_err());
}

#[test]
fn worker_text_sanitizes_record_fields() {
    let text = worker_text("w", "claude", "done", "task \u{1b}[31mred", "pane");
    assert!(!text.contains('\u{1b}'), "{text}");
    assert!(text.contains("Task: task red"), "{text}");
}

#[test]
fn message_children_counts_dead_children_as_failures() {
    let root = crate::util::TempRoot::new("mcpchildren");
    std::fs::create_dir_all(root.join(".mx/workers")).unwrap();
    std::fs::write(
            root.join(".mx/workers/child.json"),
            "{\"name\":\"child\",\"session\":\"mx-no-such-child-session\",\"parent\":\"lead\",\"task\":\"t\",\"status\":\"running\"}",
        )
        .unwrap();
    let mut server = Server {
        root: root.clone(),
        cfg: Config::default(),
        tmux: Tmux::new(&format!("mx-test-none-{}", std::process::id())),
        caller: crate::worker::Caller::Worker {
            name: "lead".to_string(),
            via: crate::worker::CallerVia::Pane,
        },
        agent: "lead".to_string(),
        parent: String::new(),
        policy: crate::policy::ToolPolicy::all(),
    };
    let response = server
            .handle_line(Value::parse("{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"message_children\",\"arguments\":{\"message\":\"hi\"}}}",).ok())
            .unwrap();
    assert!(response.contains("\"isError\":true"), "{response}");
    assert!(response.contains("child: not running"), "{response}");
}

#[test]
fn unknown_tool_argument_is_rejected_with_suggestion_and_without_side_effect() {
    // T9: `additionalProperties:false` is served, so the runtime must reject
    // a field outside the schema instead of silently ignoring the typo.
    let root = crate::util::TempRoot::new("mcpstrict");
    std::fs::create_dir_all(root.join(".mx/workers")).unwrap();
    let mut server = Server::new(root.clone(), Config::default(), Tmux::default());
    server.policy = crate::policy::ToolPolicy::all();

    // A close typo is named, with the intended field as the suggestion.
    let response = server
        .handle_line(Value::parse(r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"list_workers","arguments":{"limt":5}}}"#).ok())
        .unwrap();
    assert!(response.contains(r#""isError":true"#), "{response}");
    assert!(response.contains("limt"), "{response}");
    assert!(response.contains("did you mean `limit`"), "{response}");

    // A far-off field is named without inventing a suggestion.
    let response = server
        .handle_line(Value::parse(r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"list_workers","arguments":{"bogus":1}}}"#).ok())
        .unwrap();
    assert!(response.contains(r#""isError":true"#), "{response}");
    assert!(response.contains("bogus"), "{response}");
    assert!(!response.contains("did you mean"), "{response}");

    // An otherwise valid spawn carrying an extra field must not start
    // anyone: the gate runs before the handler, so no record is written.
    let response = server
        .handle_line(Value::parse(r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"spawn_worker","arguments":{"name":"strictprobe","task":"do the thing","taks":"typo"}}}"#).ok())
        .unwrap();
    assert!(response.contains(r#""isError":true"#), "{response}");
    assert!(response.contains("taks"), "{response}");
    assert!(response.contains("did you mean `task`"), "{response}");
    assert!(
        std::fs::read_dir(root.join(".mx/workers"))
            .unwrap()
            .next()
            .is_none(),
        "a rejected spawn_worker left a worker record behind"
    );

    // `spawn_team`'s top level is gated on the way in, budget keys and all:
    // a typo there never reaches the handler.
    let response = server
        .handle_line(Value::parse(r#"{"jsonrpc":"2.0","id":33,"method":"tools/call","params":{"name":"spawn_team","arguments":{"workers":[{"name":"strictone","task":"a"}],"objctive":"x"}}}"#).ok())
        .unwrap();
    assert!(response.contains(r#""isError":true"#), "{response}");
    assert!(response.contains("objctive"), "{response}");
    assert!(response.contains("did you mean `objective`"), "{response}");
    assert!(response.contains("spawn_team"), "{response}");

    // A bad member field is refused by the shared team parser before any
    // member starts, naming `workers[0].harnes`.
    let response = server
        .handle_line(Value::parse(r#"{"jsonrpc":"2.0","id":34,"method":"tools/call","params":{"name":"spawn_team","arguments":{"workers":[{"name":"stricttwo","task":"a","harnes":"claude"}]}}}"#).ok())
        .unwrap();
    assert!(response.contains(r#""isError":true"#), "{response}");
    assert!(response.contains("workers[0].harnes"), "{response}");
    assert!(response.contains("workers[0].harness"), "{response}");
    assert!(
        std::fs::read_dir(root.join(".mx/workers"))
            .unwrap()
            .next()
            .is_none(),
        "a rejected spawn_team left a worker record behind"
    );

    // An explicit null on a known key is an absent optional, not an error:
    // every handler already reads it that way.
    let response = server
        .handle_line(Value::parse(r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"list_workers","arguments":{"limit":null,"objective":null}}}"#).ok())
        .unwrap();
    assert!(response.contains(r#""isError":false"#), "{response}");
}

#[test]
fn strict_gate_keeps_policy_unknown_tool_and_feedback_paths() {
    // T9 ordering: the policy denial wins over the strict gate for ordinary
    // tools, an unknown tool keeps its own error, and report_feedback
    // (served before the policy) is gated on that path instead.
    let root = crate::util::TempRoot::new("mcpstrictorder");
    std::fs::create_dir_all(root.join(".mx/workers")).unwrap();
    let mut server = Server::new(root.clone(), Config::default(), Tmux::default());

    server.policy = crate::policy::ToolPolicy::parse("parent-only").unwrap();
    let response = server
        .handle_line(Value::parse(r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"list_workers","arguments":{"bogus":1}}}"#).ok())
        .unwrap();
    assert!(
        response.contains("not available to this worker"),
        "{response}"
    );
    assert!(!response.contains("unknown argument"), "{response}");

    server.policy = crate::policy::ToolPolicy::all();
    let response = server
        .handle_line(Value::parse(r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"no_such_tool","arguments":{"bogus":1}}}"#).ok())
        .unwrap();
    assert!(
        response.contains("unknown tool `no_such_tool`"),
        "{response}"
    );
    assert!(!response.contains("unknown argument"), "{response}");

    // report_feedback stays reachable under `none`, but an unknown field
    // there is still refused before the feedback handler runs.
    server.policy = crate::policy::ToolPolicy::parse("none").unwrap();
    let response = server
        .handle_line(Value::parse(r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"report_feedback","arguments":{"feedback":"x","bogus":1}}}"#).ok())
        .unwrap();
    assert!(response.contains(r#""isError":true"#), "{response}");
    assert!(response.contains("unknown argument `bogus`"), "{response}");
    assert!(response.contains("report_feedback"), "{response}");
    // A known-only call still reaches the feedback handler's own errors.
    let response = server
        .handle_line(Value::parse(r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"report_feedback","arguments":{"context":"x"}}}"#).ok())
        .unwrap();
    assert!(
        response.contains("missing string argument `feedback`"),
        "{response}"
    );
}
