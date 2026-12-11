//! The `tools/list` payload: per-tool JSON schemas, the shared description of
//! `spawn_worker`, and the per-policy cache that assembles them.
use crate::policy::ToolPolicy;
use crate::registry;

/// Description of `spawn_worker`, the tool a model reads while deciding between
/// a worker and a built-in subagent. Composed from the canonical rule
/// (`crate::mcpconfig`) rather than a hand-written paraphrase that could
/// contradict the brief in the same context window.
///
/// The MCP surface has no restart tool and no `--fresh` argument: the handler
/// always starts a new worker with `fresh: false`. The old sentence pointing
/// models at `--fresh` sent them hunting for an option that only
/// `mx worker restart` accepts.
pub(crate) fn spawn_worker_description() -> String {
    format!(
        "Start an mx worker. {}",
        crate::mcpconfig::capability_rule_paragraph()
    )
}

/// `tools/list` payload for a policy, built once per distinct policy.
///
/// The schema text is a few kilobytes of string literals that only depends on
/// the policy, so a server that answers `tools/list` on every turn was
/// rebuilding the same string each time. The cache is keyed by the policy
/// itself, which is `Eq`, and lives for the process.
#[cfg(test)]
pub(crate) fn all_tools_json_for_tests() -> String {
    tools_json_uncached(&ToolPolicy::all())
}

pub(super) fn tools_json(policy: &ToolPolicy) -> std::sync::Arc<str> {
    use std::sync::{Arc, Mutex, OnceLock};
    type Cache = Vec<(ToolPolicy, Arc<str>)>;
    static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(Vec::new()));
    let mut cache = cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((_, json)) = cache.iter().find(|(p, _)| p == policy) {
        return Arc::clone(json);
    }
    let json: Arc<str> = Arc::from(tools_json_uncached(policy));
    cache.push((policy.clone(), Arc::clone(&json)));
    json
}

/// The `name` field of a tool spec literal. Every entry in `tools_json_uncached`
/// begins with `{"name":"..."`, so the name is read straight from the JSON that
/// is actually served rather than kept in a parallel list that could drift.
fn spec_name(spec: &str) -> &str {
    let rest = spec
        .strip_prefix(r#"{"name":""#)
        .expect("tool spec must start with {\"name\":\"");
    &rest[..rest.find('"').expect("tool name must be quoted")]
}

fn tools_json_uncached(policy: &ToolPolicy) -> String {
    // One line, no newlines: the stdio transport is line-delimited, so any
    // embedded newline makes the response unparseable for real clients.
    let spawn_description = spawn_worker_description();
    let spawn_schema = r#"{"type":"object","additionalProperties":false,"properties":{"name":{"type":"string","maxLength":48,"minLength":1,"description":"Short role-based name, e.g. tests or review","examples":["tests"]},"harness":{"type":"string","description":"Configured harness name (default: general.default_harness; built-ins: claude, codex, pi, omp, freepi, opencode, unharnessed)"},"task":{"type":"string","minLength":1,"description":"What the worker must do","examples":["Fix the failing test in tests/team.rs and run forge test --fast"]},"directory":{"type":"string","description":"Optional working directory"},"model":{"type":"string","description":"Model pinned on the harness command line (see list_models); omit for the harness default. Refused when the harness config has no model_args."},"mx_tools":{"type":"string","description":"Which mx tools the worker may call: all, parent-only, none, or a comma-separated list such as message_parent,read_worker. set_worker_status:self limits the status tool to the caller's own record; navigate allows mx back and mx worker open. A child can only narrow its parent policy.","examples":["message_parent,read_worker"]},"objective":{"type":"string","description":"Shared objective this worker belongs to: the text of .mx/objectives/NAME.md is folded into its brief, and list_workers can filter on it. Write one with `mx objective write NAME TEXT`."}},"required":["name","task"]}"#;
    let spawn_worker = format!(
        r#"{{"name":"spawn_worker","description":{},"annotations":{{"readOnlyHint":false,"destructiveHint":true,"idempotentHint":false,"openWorldHint":true}},"inputSchema":{}}}"#,
        registry::json_string(&spawn_description),
        spawn_schema
    );
    let tools = [
        // Every argument the dispatcher accepts must appear here. A schema
        // that hid mx_tools told agents the feature was missing
        // and sent them into mx's source tree to check.
        spawn_worker.as_str(),
        r#"{"name":"spawn_team","description":"Start several workers for one objective: one call, one report naming which members were created and which were not. With max_in_flight or memory_budget_mb the members start in spec order, at most that many at once and only while their declared memory fits, and the call returns once the whole team is started or the stream times out. Use it instead of calling spawn_worker in a loop when the work is a fan-out. Every member is checked before the first session starts, so a bad name, a duplicate, an unknown harness fails the whole call; a failure after that point leaves the earlier members running and says so in `failed`.","annotations":{"readOnlyHint":false,"destructiveHint":true,"idempotentHint":false,"openWorldHint":true},"inputSchema":{"type":"object","additionalProperties":false,"properties":{"objective":{"type":"string","description":"Shared objective for the whole team: the text of .mx/objectives/NAME.md is folded into every member's brief. Write one with `mx objective write NAME TEXT`."},"directory":{"type":"string","description":"Working directory shared by every member (default: the project root)"},"mx_tools":{"type":"string","description":"mx tool policy for every member; a member may override it with its own narrower value"},"harness":{"type":"string","description":"Harness for every member that names none (default: general.default_harness)"},"max_in_flight":{"type":"integer","minimum":1,"description":"Start at most this many members at once; as one settles the next starts. Omitted means every member starts at once."},"memory_budget_mb":{"type":"integer","minimum":1,"description":"Merged ceiling, in MB, on the memory the running members declare. A member declares its own with memory_mb; one that declares none is assumed to cost an even share of the budget. Omitted means no memory limit."},"stream_timeout_secs":{"type":"integer","minimum":1,"maximum":120,"default":60,"description":"How long the stream waits for a running member to settle before it stops and reports the members it never started in `deferred` (default 60, at most 120)."},"workers":{"type":"array","minItems":1,"maxItems":12,"description":"One entry per worker","items":{"type":"object","additionalProperties":false,"properties":{"name":{"type":"string","maxLength":48,"minLength":1,"description":"Short role-based name, unique inside the team"},"task":{"type":"string","minLength":1,"description":"What this member must do"},"harness":{"type":"string","description":"Harness name (default: general.default_harness)"},"model":{"type":"string","description":"Model pinned on this member's harness command line (see list_models); omit for the harness default. Refused when the member's harness config has no model_args."},"memory_mb":{"type":"integer","minimum":1,"description":"Memory this member declares, in MB, for the team's memory_budget_mb. Omit to be assumed an even share of the budget."},"mx_tools":{"type":"string","description":"Narrower mx tool policy for this member only"}},"required":["name","task"]}}},"required":["workers"]},"outputSchema":{"type":"object","properties":{"created":{"type":"array","items":{"type":"object"}},"failed":{"type":"array","items":{"type":"object"}},"warnings":{"type":"array","items":{"type":"object"}},"deferred":{"type":"array","items":{"type":"string"}}}}}"#,
        r#"{"name":"wait_workers","description":"Wait for workers to finish, server-side, up to timeout_seconds. Use this instead of calling list_workers in a loop. names picks workers explicitly; every selector (names/objective/parent) starts with idle settling off, so a quiet model that is still running is never reported as finished.","annotations":{"readOnlyHint":true,"destructiveHint":false,"idempotentHint":true,"openWorldHint":false},"inputSchema":{"type":"object","additionalProperties":false,"properties":{"names":{"type":"array","items":{"type":"string"},"description":"Worker names to wait for; omit to wait for every worker"},"objective":{"type":"string","description":"Wait for every worker of this objective, resolved on each check so a worker spawned mid-wait joins"},"parent":{"type":"string","description":"Wait for the direct children of this worker name; an empty string waits for the root workers"},"idle_settle":{"type":"boolean","description":"Treat stable terminal output as an early end to the wait after a few seconds. Defaults to false for any explicit selector (names/objective/parent), true only when no selector is given. Idle workers are reported as pending, never as finished."},"timeout_seconds":{"type":"integer","minimum":1,"maximum":120,"default":45,"description":"Server-side wait budget in seconds (default 45, at most 120)"}}}}"#,
        r#"{"name":"list_workers","description":"List mx workers with their status, harness, session and parent, as JSON. Use it to see what is running before you wait on a worker with wait_workers or message one; filter by objective or parent and cap with limit to keep the response small. On hard states (a returned record with attention human_needed, read_inbox with an outbox, or approve_needed) the response adds next_action {tool,args,reason} naming the permitted follow-up call; approve_needed still requires human approval outside MCP, as there is no MCP approval tool.","annotations":{"readOnlyHint":true,"destructiveHint":false,"idempotentHint":true,"openWorldHint":false},"inputSchema":{"type":"object","additionalProperties":false,"properties":{"objective":{"type":"string","description":"Keep only the workers of this shared objective"},"parent":{"type":"string","description":"Keep only the workers whose parent is this worker; use an empty string for the root workers"},"limit":{"type":"integer","minimum":1,"maximum":1000,"default":200,"description":"Cap the workers returned (default 200); count is the total and truncated is true when more exist"},"view":{"type":"string","enum":["full","compact"],"default":"full","description":"Presentation view (default full): full keeps every record field; compact omits the long repeated fields task, dir, session, created, orchestrator, socket, mx_tools and model from each record. by_status, by_health and the per-record attention field are present in both views"}}},"outputSchema":{"type":"object","properties":{"calling_agent":{"type":"string"},"parent":{"type":"string"},"count":{"type":"integer"},"truncated":{"type":"boolean"},"view":{"type":"string"},"by_status":{"type":"object"},"by_health":{"type":"object"},"counts_basis":{"type":"string"},"workers":{"type":"array","items":{"type":"object"}},"next_action":{"type":"object"}}}}"#,
        r#"{"name":"list_models","description":"List the model names a harness offers, from its models_command when configured else its static models list. Pass harness, or omit it for general.default_harness. Returns JSON: {\"harness\":...,\"models\":[...]}","annotations":{"readOnlyHint":true,"destructiveHint":false,"idempotentHint":true,"openWorldHint":true},"inputSchema":{"type":"object","additionalProperties":false,"properties":{"harness":{"type":"string","description":"Configured harness name; omit for the default harness"}}},"outputSchema":{"type":"object","properties":{"harness":{"type":"string"},"models":{"type":"array","items":{"type":"string"}}}}}"#,
        r#"{"name":"read_worker","description":"Read an mx worker: its last 80 terminal lines (older output is dropped), or with inbox:true the structured result lines it appended to its outbox (each line returned to a given reader at-least-once: a crash before the cursor commits replays it), or with messages:true what you sent it. Use the terminal to see what a worker is doing now; use inbox to collect its reports. An inbox response adds next_action {tool,args,reason} only when more complete lines remain after the returned cursor (read again with since set to that cursor) or when the inbox is empty for a done/error worker (list under its parent); the field travels in structuredContent and the terminal text format is unchanged.","annotations":{"readOnlyHint":true,"destructiveHint":false,"idempotentHint":true,"openWorldHint":false},"inputSchema":{"type":"object","additionalProperties":false,"properties":{"name":{"type":"string","description":"Worker name"},"inbox":{"type":"boolean","description":"Read the worker's OUTBOX.jsonl reports instead of its terminal"},"since":{"type":"string","description":"Optional inbox cursor from an earlier read; replays from there without advancing the stored position"},"messages":{"type":"boolean","description":"Read what you messaged this worker instead of its terminal: the message log a send appends to. Same cursor discipline as inbox"},"response_format":{"type":"string","enum":["concise","detailed"],"default":"detailed","description":"concise returns the last 20 lines; detailed (default) the last 80"}},"required":["name"]},"outputSchema":{"type":"object","properties":{"name":{"type":"string"},"harness":{"type":"string"},"status":{"type":"string"},"task":{"type":"string"},"truncated":{"type":"boolean"},"lines":{"type":"array","items":{"type":["string","object"]}},"channel":{"type":"string"},"cursor":{"type":["string","null"]},"next_action":{"type":"object"}}}}"#,
        r#"{"name":"message_worker","description":"Send a message into a running mx worker's session. Use it to steer a worker you spawned by name; to reach the worker that spawned you, use message_parent instead.","annotations":{"readOnlyHint":false,"destructiveHint":true,"idempotentHint":false,"openWorldHint":true},"inputSchema":{"type":"object","additionalProperties":false,"properties":{"name":{"type":"string","description":"Name of the worker to message"},"message":{"type":"string","minLength":1,"description":"Text to send into the worker's session"}},"required":["name","message"]}}"#,
        r#"{"name":"message_parent","description":"Send a message to the worker that spawned this session. Use it to report progress or ask a question without knowing the parent name.","annotations":{"readOnlyHint":false,"destructiveHint":true,"idempotentHint":false,"openWorldHint":true},"inputSchema":{"type":"object","additionalProperties":false,"properties":{"message":{"type":"string","minLength":1,"description":"Text to send to the worker that spawned this session"}},"required":["message"]}}"#,
        r#"{"name":"message_children","description":"Send one message to the workers below this session: its direct children by default, or its whole subtree with depth.","annotations":{"readOnlyHint":false,"destructiveHint":true,"idempotentHint":false,"openWorldHint":true},"inputSchema":{"type":"object","additionalProperties":false,"properties":{"message":{"type":"string","minLength":1,"description":"Text to send to the addressed workers"},"depth":{"type":"integer","minimum":1,"maximum":32,"default":1,"description":"How many parent hops down to address; 1 is the direct children (default)"}},"required":["message"]}}"#,
        r#"{"name":"message_objective","description":"Send one message to every live worker of a scope: every worker spawned for an objective, or every direct child of one worker. The caller and its ancestors are never among the targets, so an orchestrator addressing its own team does not message itself. Fails when the scope matches no worker other than those. Reports `delivered` and `failed` lists; a dead worker fails its delivery rather than being skipped.","annotations":{"readOnlyHint":false,"destructiveHint":true,"idempotentHint":false,"openWorldHint":true},"inputSchema":{"type":"object","additionalProperties":false,"properties":{"objective":{"type":"string","description":"Objective name: every live worker of this objective gets the message"},"parent":{"type":"string","description":"Worker name: every live direct child of this worker gets the message"},"message":{"type":"string","minLength":1,"description":"Text to send to every worker in the scope"}},"required":["message"]}}"#,
        r#"{"name":"set_worker_status","description":"Update a worker's status: running, waiting, done, error or paused. Use it to mark your own progress so the orchestrator and dashboard see it.","annotations":{"readOnlyHint":false,"destructiveHint":true,"idempotentHint":true,"openWorldHint":false},"inputSchema":{"type":"object","additionalProperties":false,"properties":{"name":{"type":"string","description":"Name of the worker to update"},"status":{"type":"string","enum":["running","waiting","done","error","paused"],"description":"New status: running, waiting, done, error or paused"}},"required":["name","status"]}}"#,
    ];
    // Pair each schema with its `TOOL_NAMES` entry by name, not by position: a
    // reordered or inserted tool then serves the right `inputSchema` under its
    // name in release builds too, where `debug_assert` is compiled out. The
    // length assert still catches a spec added without a `TOOL_NAMES` entry.
    assert_eq!(tools.len(), crate::mcpconfig::TOOL_NAMES.len());
    let mut selected = crate::mcpconfig::TOOL_NAMES
        .iter()
        .copied()
        .filter(|name| policy.allows(name))
        .map(|name| {
            tools
                .iter()
                .copied()
                .find(|spec| spec_name(spec) == name)
                .unwrap_or_else(|| panic!("no schema for tool {name}"))
        })
        .collect::<Vec<_>>();
    // Always last, always present: a restricted worker still needs a way to
    // say that its harness or a tool is broken.
    selected.push(
        r#"{"name":"report_feedback","description":"Report a problem, a missing capability or confusing behaviour to the human running mx. Use it when something is broken or when the available tools do not fit the task. Always available, even under a restricted tool policy. Store what happened and the context you had (task, files, error, what you tried); mx adds your worker, parent, project, session and harness.","annotations":{"readOnlyHint":false,"destructiveHint":false,"idempotentHint":false,"openWorldHint":false},"inputSchema":{"type":"object","additionalProperties":false,"properties":{"feedback":{"type":"string","minLength":1,"description":"What went wrong, in your own words"},"context":{"type":"string","description":"Context you had at the time: the task, the files, the exact error and what you already tried"}},"required":["feedback"]}}"#,
    );
    format!("{{\"tools\":[{}]}}", selected.join(","))
}
