//! Minimal MCP server over stdio.
//!
//! Harnesses discover mx as a native tool through their MCP support, so
//! delegation is a tool call rather than a shell command they might skip.
use crate::config::Config;
use crate::registry;
use crate::tmux::Tmux;
use crate::worker::{self, SpawnRequest};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc;

/// MCP revisions this server can speak. The list is oldest to newest.
const PROTOCOL_VERSIONS: &[&str] = &["2024-11-05", "2025-03-26", "2025-06-18", "2025-11-25"];
const LATEST_PROTOCOL_VERSION: &str = "2025-11-25";

/// Longest input line accepted, in bytes. A line that never sees a `\n` (a
/// broken harness, or a hostile peer) would otherwise grow until the process
/// OOMs; past this cap the read is refused and the connection ends.
const MAX_LINE_BYTES: usize = 8 * 1024 * 1024;

/// Most `wait_workers`/`spawn_team` calls allowed to run on their own thread at
/// once. Each one parks a thread for up to WAIT_WORKERS_MAX_SEC; a harness that
/// loops those calls would otherwise exhaust threads and memory. Beyond this the
/// read loop waits for a slot (backpressure), so the thread count stays bounded.
const MAX_BLOCKING_CALLS: usize = 8;

/// Statuses accepted by the set_worker_status tool. This must stay in sync
/// with the enum in its input schema.
const WORKER_STATUSES: &[&str] = &["running", "waiting", "done", "error", "paused"];

#[derive(Clone)]
pub struct Server {
    root: PathBuf,
    cfg: Config,
    tmux: Tmux,
    /// Name of the worker owning this MCP server. `--self`, or MX_AGENT.
    agent: String,
    /// Name of that worker's parent. `--parent`, or MX_PARENT.
    parent: String,
    /// mx tools this worker may call. Loaded from its record, from `MX_TOOLS`
    /// as a fallback, or unrestricted when neither is present.
    policy: crate::policy::ToolPolicy,
}

impl Server {
    pub fn new(root: PathBuf, cfg: Config, tmux: Tmux) -> Server {
        // The pane (or controlling pty) is the authority, not MX_AGENT: a
        // worker can unset the environment, and a blank identity used to mean
        // "orchestrator" with every tool allowed. `caller_identity` reads the
        // tmux session first and only falls back to the environment when the
        // process has no terminal at all.
        let agent = crate::worker::caller_identity(&root).unwrap_or_default();
        let parent = std::env::var("MX_PARENT").unwrap_or_default();
        let policy = policy_for(&root, &agent);
        Server {
            root,
            cfg,
            tmux,
            agent,
            parent,
            policy,
        }
    }

    /// Build a server that already knows its owning worker, for hosts that do
    /// not forward the worker environment to MCP children.
    ///
    /// `self_name` is the worker running this server; `parent_name` is the
    /// worker that spawned it. Mixing them made `message_parent` self-send.
    pub fn with_identity(
        root: PathBuf,
        cfg: Config,
        tmux: Tmux,
        self_name: String,
        parent_name: String,
    ) -> Server {
        Server {
            policy: policy_for(&root, &self_name),
            root,
            cfg,
            tmux,
            agent: self_name,
            parent: parent_name,
        }
    }

    pub fn run(&mut self) -> Result<(), String> {
        let stdin = std::io::stdin();
        // `wait_workers` blocks up to WAIT_WORKERS_MAX_SEC and `spawn_team`
        // streams its members, so those two calls run on their own thread and
        // the loop keeps reading: a `ping` or a `list_workers` is answered
        // while they wait. Every other call stays inline, which keeps the
        // responses in request order.
        //
        // The number of such threads is bounded by a semaphore: a harness that
        // loops these calls cannot spawn threads without limit. When the limit
        // is reached the read loop blocks on a token (backpressure) instead of
        // spawning, so the worst case is a fixed thread count, not an OOM.
        let (slots_tx, slots_rx) = mpsc::sync_channel(MAX_BLOCKING_CALLS);
        for _ in 0..MAX_BLOCKING_CALLS {
            slots_tx.send(()).ok();
        }
        let mut blocking = Vec::new();
        let mut input = stdin.lock();
        loop {
            let line = match read_line(&mut input, MAX_LINE_BYTES) {
                Ok(Some(line)) => line,
                Ok(None) => break,
                Err(err) => return Err(format!("cannot read MCP input: {}", err)),
            };
            if line.trim().is_empty() {
                continue;
            }
            // Parse once: the same `Value` feeds both the blocking decision
            // and the handler, so a request is no longer parsed twice.
            let request = Value::parse(&line).ok();
            if blocks_the_loop(&request) {
                // Take a slot before spawning; this parks the loop when the
                // in-flight blocking calls are already at the cap.
                if slots_rx.recv().is_err() {
                    break;
                }
                let mut server = self.clone();
                let slots_tx = slots_tx.clone();
                blocking.push(std::thread::spawn(move || {
                    let response = server.handle_line(request);
                    if let Err(err) = write_response(response.as_deref()) {
                        crate::log::error("mcp", &err);
                    }
                    // Return the slot so the next blocking call may proceed.
                    let _ = slots_tx.send(());
                }));
                continue;
            }
            let response = self.handle_line(request);
            write_response(response.as_deref())?;
        }
        // A client that closes stdin while a wait is still in flight must get
        // its answer, so the threads are joined instead of dropped.
        for handle in blocking {
            if handle.join().is_err() {
                crate::log::error("mcp", "blocking tool panicked");
            }
        }
        Ok(())
    }

    fn handle_line(&mut self, request: Option<Value>) -> Option<String> {
        let request = match request {
            Some(v) => v,
            None => {
                return Some(error_response(Value::Null, -32700, "parse error"));
            }
        };
        let Some(obj) = request.as_object() else {
            // A non-object request is malformed JSON-RPC, not a notification:
            // answer so a waiting client does not hang.
            return Some(error_response(Value::Null, -32600, "invalid request"));
        };
        let id = obj_get(obj, "id").cloned().unwrap_or(Value::Null);
        let method = obj_get(obj, "method").and_then(Value::as_str).unwrap_or("");
        // Notifications carry no id and must not receive a response.
        if !obj.iter().any(|(k, _)| k == "id") {
            return None;
        }
        // JSON-RPC 2.0 allows a string, number or null id. An object or array
        // id is a malformed request, not one to answer with `id:null`: that
        // told the client its request had been handled.
        if !matches!(&id, Value::Number(_) | Value::String(_) | Value::Null) {
            return Some(error_response(Value::Null, -32600, "invalid request"));
        }
        match method {
            "initialize" => {
                let requested = obj_get(obj, "params")
                    .and_then(Value::as_object)
                    .and_then(|p| obj_get(p, "protocolVersion"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let protocol = if PROTOCOL_VERSIONS.contains(&requested) {
                    requested
                } else {
                    LATEST_PROTOCOL_VERSION
                };
                // Deliberately not `instructions_body()`. A harness launched by
                // mx already carries the full capability text in its system
                // prompt (the brief), and one launched outside mx reads the
                // project file block. Repeating the prose here was the third
                // copy in the same context window. Send only what neither of
                // those can state: which of the advertised tools this process
                // may actually call.
                //
                // The list is the effective policy, not `TOOL_NAMES`: a
                // restricted worker gets exactly the names `tools/list` will
                // serve, because naming a tool every call refuses is what made
                // a model keep retrying a hidden one.
                let mut names = self
                    .policy
                    .names()
                    .into_iter()
                    // `navigate` is a policy name for the CLI verbs, not an
                    // MCP tool, so it must not appear in a tools sentence.
                    .filter(|name| *name != crate::policy::NAVIGATE)
                    .collect::<Vec<_>>();
                // The feedback box is never policy-gated; name it even for a
                // `none` worker, or it will never think to report a problem.
                if !names.contains(&crate::mcpconfig::FEEDBACK_TOOL) {
                    names.push(crate::mcpconfig::FEEDBACK_TOOL);
                }
                let available = names.join(", ");
                let instructions = if self.policy.is_unrestricted() {
                    format!("The mx worker tools are available in this session: {available}.")
                } else if available.is_empty() {
                    // `describe()` says "none" for this case too; an empty
                    // list after the colon read as a truncated sentence.
                    "This worker may call no mx tools.".to_string()
                } else {
                    format!("This worker may call only these mx tools: {available}.")
                };
                Some(success(
                    id,
                    &format!(
                        "{{\"protocolVersion\":{},\"capabilities\":{{\"tools\":{{}}}},\"serverInfo\":{{\"name\":\"mx\",\"version\":{}}},\"instructions\":{}}}",
                        registry::json_string(protocol),
                        registry::json_string(crate::util::version()),
                        registry::json_string(&instructions),
                    ),
                ))
            }
            // `tools_json` returns a cached `Arc<str>`; `success` only needs
            // `&str`, so this clones the refcount, never the schema text.
            "tools/list" => {
                let payload = tools_json(&self.policy);
                Some(success(id, &payload))
            }
            "tools/call" => {
                let Some(params) = obj_get(obj, "params").and_then(Value::as_object) else {
                    return Some(error_response(
                        id,
                        -32602,
                        "invalid params: tools/call requires an object",
                    ));
                };
                let Some(name) = obj_get(params, "name").and_then(Value::as_str) else {
                    return Some(error_response(
                        id,
                        -32602,
                        "invalid params: tools/call requires a string name",
                    ));
                };
                if name.is_empty() {
                    return Some(error_response(
                        id,
                        -32602,
                        "invalid params: tools/call requires a non-empty name",
                    ));
                }
                let args = match obj_get(params, "arguments") {
                    None | Some(Value::Null) => None,
                    Some(Value::Object(items)) => Some(items),
                    Some(_) => {
                        return Some(error_response(
                            id,
                            -32602,
                            "invalid params: arguments must be an object",
                        ))
                    }
                };
                let result = self.call_tool(name, args);
                Some(match result {
                    Ok(text) => tool_success(&id, &text, false),
                    Err(text) => {
                        // A tool error reaches the harness as text, where it is
                        // easy for a model to swallow. The log is where the
                        // next session finds what actually went wrong.
                        crate::log::error(&format!("mcp {}", name), &text);
                        tool_success(&id, &text, true)
                    }
                })
            }
            "ping" => Some(success(id, "{}")),
            _ => Some(error_response(id, -32601, "method not found")),
        }
    }

    fn call_tool(
        &mut self,
        name: &str,
        args: Option<&Vec<(String, Value)>>,
    ) -> Result<String, String> {
        // The feedback box is a safety valve: even a `none` worker must be able
        // to say that something is broken. It is served before the allowlist,
        // and `tools/list` advertises it for every policy for the same reason.
        if name == crate::mcpconfig::FEEDBACK_TOOL {
            return self.report_feedback(args);
        }
        // The allowlist is enforced here, not only in `tools/list`: a harness
        // or script that calls a hidden tool by name must be refused.
        if !self.policy.allows(name) {
            // A denial that only says "no" is a dead end the model retries.
            // The policy names what the caller may do instead - the allowlist,
            // and the completion channel when the policy keeps it - so the
            // refusal reads as a redirect.
            return Err(match self.policy.denial_hint(name) {
                Some(hint) => {
                    format!("tool {} is not available to this worker; {}", name, hint)
                }
                None => format!("tool {} is not available to this worker", name),
            });
        }
        // One thin arm per tool: each handler is the verbatim body of the old
        // match arm, so the JSON, error codes and side effects are unchanged.
        match name {
            "spawn_worker" => self.spawn_worker(args),
            "spawn_team" => self.spawn_team(args),
            "list_workers" => self.list_workers(args),
            "list_models" => self.list_models(args),
            "read_worker" => self.read_worker(args),
            "message_worker" => self.message_worker(args),
            "message_parent" => self.message_parent(args),
            "message_children" => self.message_children(args),
            "message_objective" => self.message_objective(args),
            "set_worker_status" => self.set_worker_status(args),
            "wait_workers" => self.wait_workers(args),
            other => Err(format!("unknown tool `{}`", other)),
        }
    }

    fn spawn_worker(&self, args: Option<&Vec<(String, Value)>>) -> Result<String, String> {
        let agent_name = string_arg(args, "name")?;
        // `task` is required by the schema: an empty task would create
        // a waiting worker instead of reporting the client mistake.
        let task = string_arg(args, "task")?;
        if task.trim().is_empty() {
            return Err("argument `task` must not be empty".to_string());
        }
        let harness = optional_string_arg(args, "harness")?
            .unwrap_or_else(|| self.cfg.general.default_harness.clone());
        let dir = optional_string_arg(args, "directory")?.map(PathBuf::from);
        let mx_tools = optional_string_arg(args, "mx_tools")?;
        let objective = optional_string_arg(args, "objective")?.unwrap_or_default();
        let model = optional_string_arg(args, "model")?.unwrap_or_default();
        let spawned = worker::spawn(
            &self.root,
            &self.cfg,
            &self.tmux,
            SpawnRequest {
                name: agent_name.clone(),
                harness,
                task,
                dir,
                resume: false,
                fresh: false,
                created: None,
                orchestrator: None,
                // The caller is the parent, not the caller's own
                // parent. Using `self.parent` made every grandchild
                // appear under its grandparent and flattened the
                // tree by one level. `self.agent` is authoritative
                // here: it comes from --self or MX_AGENT, not from
                // the MCP child environment.
                parent: if self.agent.is_empty() {
                    None
                } else {
                    Some(self.agent.clone())
                },
                prime_session_file: None,
                prime_session_id: None,
                mx_tools,
                objective,
                model,
                memory_mb: None,
                pending: false,
                approve_timeout_secs: 0,
                hook_args: None,
            },
        )?;
        let parent_label = if self.agent.is_empty() {
            "the orchestrator".to_string()
        } else {
            crate::util::display_safe(&self.agent, false)
        };
        Ok(format!(
            "Started `{}` in session {} using {}. It appears under {} in the dashboard.",
            crate::util::display_safe(&spawned.agent.name, false),
            spawned.agent.session,
            spawned.agent.harness,
            parent_label
        ))
    }

    fn spawn_team(&self, args: Option<&Vec<(String, Value)>>) -> Result<String, String> {
        let workers = array_arg(args, "workers")?;
        let mut object = Vec::new();
        if let Some(value) = args.and_then(|a| obj_get(a, "objective")) {
            object.push(("objective".to_string(), value.clone()));
        }
        if let Some(value) = args.and_then(|a| obj_get(a, "directory")) {
            object.push(("directory".to_string(), value.clone()));
        }
        if let Some(value) = args.and_then(|a| obj_get(a, "mx_tools")) {
            object.push(("mx_tools".to_string(), value.clone()));
        }
        if let Some(value) = args.and_then(|a| obj_get(a, "harness")) {
            object.push(("harness".to_string(), value.clone()));
        }
        object.push(("workers".to_string(), Value::Array(workers.clone())));
        // Streaming budget. Absent means "start everyone at once", which is
        // what the tool did before; a member may also declare its own
        // `memory_mb` inside the workers array.
        for (key, label) in [
            ("max_in_flight", "max_in_flight"),
            ("memory_budget_mb", "memory_budget_mb"),
        ] {
            if let Some(value) = args.and_then(|a| obj_get(a, key)) {
                if !matches!(value, Value::Null) {
                    if value.as_u64().is_none_or(|n| n == 0) {
                        return Err(format!("argument `{}` must be a positive integer", label));
                    }
                    object.push((key.to_string(), value.clone()));
                }
            }
        }
        // An MCP call is bounded by the tool timeout, so the stream's settle
        // wait defaults to something that fits inside it instead of the CLI's
        // generous hour.
        let settle_secs = optional_u64_arg(args, "stream_timeout_secs")?
            .unwrap_or(60)
            .clamp(1, crate::mcpconfig::WAIT_WORKERS_MAX_SEC);
        object.push((
            "stream_timeout_secs".to_string(),
            Value::Number(settle_secs.to_string()),
        ));
        // One parser for both surfaces: the CLI reads the same shape
        // from a file, so a spec that works here works there.
        let spec =
            worker::team_spec_from_json(&Value::Object(object), &self.cfg.general.default_harness)?;
        let parent = if self.agent.is_empty() {
            None
        } else {
            Some(self.agent.clone())
        };
        // Copy the budget out before `requests` consumes the spec.
        let budget = spec.budget;
        let requests = spec.requests(parent, &self.cfg.general.default_harness);
        let team = worker::spawn_team(&self.root, &self.cfg, &self.tmux, requests, budget)?;
        Ok(team.to_json())
    }

    fn list_workers(&self, args: Option<&Vec<(String, Value)>>) -> Result<String, String> {
        let objective = optional_string_arg(args, "objective")?;
        let parent = optional_string_arg(args, "parent")?;
        let mut workers = registry::list(&self.root)?;
        // Filtering happens before the status refresh: a team of
        // thirty workers must not pay thirty tmux probes to answer a
        // question about four of them.
        if let Some(name) = objective.as_deref() {
            let slug = crate::objective::slug(name);
            workers.retain(|w| &*w.objective == slug.as_str());
        }
        if let Some(name) = parent.as_deref() {
            // An empty string selects the root workers, whose parent
            // field is empty. No sentinel name, so a worker really
            // called "root" stays addressable.
            workers.retain(|w| &*w.parent == name);
        }
        // Same status calculation as `mx worker list --json`. A
        // tmux-only copy reported a Prime worker as exited when its
        // daemon session was still working.
        let _ = worker::refresh_statuses(&self.root, Some(&self.cfg), &mut workers, false);
        // Same serializer as the CLI list: a second, hand-written
        // subset silently drifted from the registry and hid
        // depth/socket from every MCP consumer.
        // Stream the worker objects straight into the response buffer: the
        // registry serializer already emits one line per worker, so an
        // intermediate Vec plus a join only copied every record twice.
        let mut out = String::from("{\"calling_agent\":");
        out.push_str(&registry::json_string(if self.agent.is_empty() {
            "orchestrator"
        } else {
            &self.agent
        }));
        out.push_str(",\"parent\":");
        out.push_str(&registry::json_string(&self.parent));
        out.push_str(",\"workers\":[");
        for (i, worker) in workers.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str(&registry::to_json_line(worker));
        }
        out.push_str("]}");
        Ok(out)
    }

    fn list_models(&self, args: Option<&Vec<(String, Value)>>) -> Result<String, String> {
        let name = optional_string_arg(args, "harness")?
            .unwrap_or_else(|| self.cfg.general.default_harness.clone());
        let harness = crate::commands::resolve_harness(&self.cfg, &name)?;
        let models = crate::commands::harness_models(harness)?;
        let list = models
            .iter()
            .map(|m| registry::json_string(m))
            .collect::<Vec<_>>()
            .join(",");
        Ok(format!(
            "{{\"harness\":{},\"models\":[{}]}}",
            registry::json_string(&harness.name),
            list
        ))
    }

    fn read_worker(&self, args: Option<&Vec<(String, Value)>>) -> Result<String, String> {
        let name = string_arg(args, "name")?;
        let mut a = find(&self.root, &name)?;
        // `inbox: true` reads the structured reports a worker
        // appended to its OUTBOX.jsonl instead of its terminal. Only
        // complete new lines come back, and the cursor advances, so a
        // parent that calls this twice cannot see the same report
        // twice. A worker with no outbox is an empty read, not an
        // error: it simply never reported.
        let inbox_flag = optional_bool_arg(args, "inbox")?.unwrap_or(false);
        let messages_flag = optional_bool_arg(args, "messages")?.unwrap_or(false);
        // A channel read reports the record's own status line and never
        // touches the pane, so the tmux probe is pure cost there.
        if inbox_flag || messages_flag {
            return self.read_channel(args, &a, inbox_flag);
        }
        // Refresh before reporting: the registry record alone said
        // "running" for a dead or vanished session, so a client
        // checking isError saw success on a worker that was gone.
        let _ = worker::refresh_statuses(
            &self.root,
            Some(&self.cfg),
            std::slice::from_mut(&mut a),
            false,
        );
        // has_session is true for a dead pane too (remain-on-exit),
        // and capturing that pane returns the harness final output.
        let target = crate::worker::tmux_for(&a);
        let output = if target.has_session(&a.session) {
            crate::util::sanitize_terminal_text(&target.capture(&a.session, 80)?)
        } else {
            return Err(format!(
                "worker `{}` has no session (status: {})",
                crate::util::display_safe(&a.name, false),
                a.status_label()
            ));
        };
        Ok(worker_text(
            &a.name,
            &a.harness,
            a.status_label(),
            &a.task,
            &output,
        ))
    }

    fn message_worker(&self, args: Option<&Vec<(String, Value)>>) -> Result<String, String> {
        let name = string_arg(args, "name")?;
        let message = string_arg(args, "message")?;
        // An empty string would just press Enter in the target
        // pane; the CLI refuses an empty message, so match it.
        if message.trim().is_empty() {
            return Err("argument `message` must not be empty".to_string());
        }
        let a = find(&self.root, &name)?;
        // has_session stays true for a dead pane (remain-on-exit),
        // which sent keys into a harness that was already gone.
        if !crate::worker::tmux_for(&a).session_live(&a.session) {
            return Err(format!(
                "worker `{}` is not running",
                crate::util::display_safe(&name, false)
            ));
        }
        // Same locked send the CLI uses: send_text + status write
        // must not interleave with a concurrent kill, which would
        // otherwise resurrect the record it just removed.
        // Name the sender: a parent reading its message log must be
        // able to tell its children apart, and an empty `from` made
        // every child anonymous.
        worker::send_as(&self.root, &name, &self.agent, &message)?;
        Ok(format!(
            "Message sent to `{}`.",
            crate::util::display_safe(&name, false)
        ))
    }

    fn message_parent(&self, args: Option<&Vec<(String, Value)>>) -> Result<String, String> {
        let message = string_arg(args, "message")?;
        if message.trim().is_empty() {
            return Err("argument `message` must not be empty".to_string());
        }
        if self.parent.is_empty() {
            return Err("this worker has no parent".to_string());
        }
        let parent = self.parent.clone();
        let a = find(&self.root, &parent)?;
        if !crate::worker::tmux_for(&a).session_live(&a.session) {
            return Err(format!(
                "parent `{}` is not running",
                crate::util::display_safe(&parent, false)
            ));
        }
        worker::send_as(&self.root, &parent, &self.agent, &message)?;
        Ok(format!(
            "Message sent to parent `{}`.",
            crate::util::display_safe(&parent, false)
        ))
    }

    fn message_children(&self, args: Option<&Vec<(String, Value)>>) -> Result<String, String> {
        let message = string_arg(args, "message")?;
        if message.trim().is_empty() {
            return Err("argument `message` must not be empty".to_string());
        }
        if self.agent.is_empty() {
            return Err("this session is not a worker".to_string());
        }
        let me = self.agent.clone();
        // depth 1 is the direct children, which is what a broadcast
        // meant before there was a knob; a deeper value reaches a
        // subtree, which is how a team leader addresses its squad
        // without messaging each descendant by name.
        let depth = match args.and_then(|a| obj_get(a, "depth")) {
            None | Some(Value::Null) => 1,
            Some(value) => value
                .as_u64()
                .ok_or("argument `depth` must be an integer")?,
        };
        if depth == 0 {
            return Err("argument `depth` must be at least 1".to_string());
        }
        // One implementation for both surfaces: `mx worker children
        // --depth N` and this tool must agree on who is below the
        // caller, or a leader addresses a different squad than the
        // one it listed.
        let children = crate::worker::subtree(&self.root, &me, depth)?;
        if children.is_empty() {
            return Ok("No children to message.".to_string());
        }
        let mut sent = Vec::new();
        let mut failed = Vec::new();
        for child in children {
            if !crate::worker::tmux_for(&child).session_live(&child.session) {
                // A dead child is a delivery failure, not something to
                // skip silently: a broadcast to nobody must not look
                // like a success.
                failed.push(format!(
                    "{}: not running",
                    crate::util::display_safe(&child.name, false)
                ));
                continue;
            }
            match worker::send_as(&self.root, &child.name, &self.agent, &message) {
                Ok(_) => sent.push(crate::util::display_safe(&child.name, false)),
                Err(e) => failed.push(format!(
                    "{}: {}",
                    crate::util::display_safe(&child.name, false),
                    e
                )),
            }
        }
        let report = format!(
            "Sent to: {}. Failed: {}.",
            if sent.is_empty() {
                "none".to_string()
            } else {
                sent.join(", ")
            },
            if failed.is_empty() {
                "none".to_string()
            } else {
                failed.join("; ")
            }
        );
        if sent.is_empty() {
            return Err(report);
        }
        Ok(report)
    }

    fn message_objective(&self, args: Option<&Vec<(String, Value)>>) -> Result<String, String> {
        let message = string_arg(args, "message")?;
        if message.trim().is_empty() {
            return Err("argument `message` must not be empty".to_string());
        }
        let objective = optional_string_arg(args, "objective")?.unwrap_or_default();
        let parent = optional_string_arg(args, "parent")?;
        // Both selectors at once used to prefer `objective` in silence, so the
        // caller got a broadcast it did not ask for. Refuse the ambiguity.
        if !objective.trim().is_empty() && parent.is_some() {
            return Err("arguments `objective` and `parent` are mutually exclusive".to_string());
        }
        let scope = match (objective.trim().is_empty(), parent) {
            (false, _) => crate::worker::BroadcastScope::Objective(objective),
            (true, Some(parent)) => crate::worker::BroadcastScope::Parent(parent),
            (true, None) => {
                return Err("one of `objective` or `parent` is required".to_string());
            }
        };
        let result = crate::worker::broadcast(&self.root, &self.agent, &scope, &message)?;
        let report = format!(
            "Delivered to: {}. Failed: {}.",
            if result.delivered.is_empty() {
                "none".to_string()
            } else {
                result
                    .delivered
                    .iter()
                    .map(|n| crate::util::display_safe(n, false))
                    .collect::<Vec<_>>()
                    .join(", ")
            },
            if result.failed.is_empty() {
                "none".to_string()
            } else {
                result
                    .failed
                    .iter()
                    .map(|n| crate::util::display_safe(n, false))
                    .collect::<Vec<_>>()
                    .join("; ")
            }
        );
        if result.delivered.is_empty() {
            return Err(report);
        }
        Ok(report)
    }

    fn set_worker_status(&self, args: Option<&Vec<(String, Value)>>) -> Result<String, String> {
        let name = string_arg(args, "name")?;
        // `:self` is enforced against the identity the server was
        // started with, not against a value the worker can send.
        if self.policy.status_self_only() && name != self.agent {
            return Err(
                "tool set_worker_status:self does not allow setting another worker's status"
                    .to_string(),
            );
        }
        let status = string_arg(args, "status")?;
        if !WORKER_STATUSES.contains(&status.as_str()) {
            return Err(format!(
                "invalid status '{}' (use {})",
                status,
                WORKER_STATUSES.join(", ")
            ));
        }
        worker::set_status(&self.root, &name, &status)?;
        Ok(format!(
            "{} is now {}.",
            crate::util::display_safe(&name, false),
            status
        ))
    }

    fn wait_workers(&self, args: Option<&Vec<(String, Value)>>) -> Result<String, String> {
        let timeout = optional_u64_arg(args, "timeout_seconds")?
            .unwrap_or(45)
            .clamp(1, crate::mcpconfig::WAIT_WORKERS_MAX_SEC);
        let names: Option<Vec<String>> = match args.and_then(|a| obj_get(a, "names")) {
            Some(Value::Null) | None => None,
            Some(v) => Some(
                v.as_array_strings()
                    .ok_or("argument `names` must be a string array")?,
            ),
        };
        let objective = optional_string_arg(args, "objective")?.unwrap_or_default();
        let parent = optional_string_arg(args, "parent")?;
        // A scoped wait never settles on idle output on its own: a
        // wave join that reads quiet as done reports a whole team
        // finished when only the quiet half stopped talking. An
        // explicit name list is a scope as well: a model that is
        // loading or thinking without printing is still running.
        let named = names.as_ref().is_some_and(|n| !n.is_empty());
        let scoped = named || !objective.trim().is_empty() || parent.is_some();
        let idle_settle = optional_bool_arg(args, "idle_settle")?.unwrap_or(!scoped);
        crate::worker::wait(
            &self.root,
            &crate::worker::WaitRequest {
                names,
                objective,
                parent,
                idle_settle,
                timeout_secs: timeout,
            },
        )
    }

    /// Append one report to the machine-wide feedback box. The context is
    /// whatever the agent chose to include; the identity is mx's, so the human
    /// reading the box knows which worker and project to look at.
    fn report_feedback(&self, args: Option<&Vec<(String, Value)>>) -> Result<String, String> {
        let feedback = string_arg(args, "feedback")?;
        if feedback.trim().is_empty() {
            return Err("argument `feedback` must not be empty".to_string());
        }
        let context = optional_string_arg(args, "context")?.unwrap_or_default();
        // The box is machine-wide and a human reads it in a terminal: an escape
        // sequence an agent pasted must not reach it. Newlines stay, a report
        // is written in paragraphs.
        let feedback = crate::util::display_safe(&feedback, true);
        let context = crate::util::display_safe(&context, true);
        let file = crate::feedback::path();
        let entry = crate::feedback::new(&self.root, feedback, context);
        crate::feedback::append(&file, &entry)?;
        Ok(format!(
            "Feedback saved to {}. It is kept on this machine, not in the project.",
            file.display()
        ))
    }

    /// The `inbox: true` / `messages: true` branch of `read_worker`: read
    /// one cursor-disciplined channel of the worker and format the report.
    /// The two channels differ only in reader, log tag and path label;
    /// the output strings must stay byte-identical to the old branches.
    fn read_channel(
        &self,
        args: Option<&Vec<(String, Value)>>,
        a: &registry::Worker,
        inbox: bool,
    ) -> Result<String, String> {
        // A channel is scoped to the caller's own subtree, the same set the
        // CLI's `mx worker inbox` and `mx worker messages` use: the outbox is
        // where a worker files its reports and the message log is how its
        // parent talks to it, so a child reading a sibling's was reading
        // another team's conversation. The caller is `self.agent` - the
        // `--self` the server was started with - not the environment. The
        // terminal branch is the `capture` capability and stays unscoped.
        let scope = crate::commands::readable_workers(&self.root, &self.agent)?;
        if let Some(allowed) = &scope {
            if !allowed.contains(&*a.name) {
                return Err(crate::commands::outside_channel_scope(&a.name, allowed));
            }
        }
        let since = optional_string_arg(args, "since")?
            .map(|text| crate::inbox::Cursor::decode(&text))
            .transpose()?;
        let options = crate::inbox::Options {
            since,
            reset: false,
            // An explicit cursor is a replay: it must not move the stored
            // position, or the parent would skip reports.
            persist: since.is_none(),
        };
        let (outcome, tag, label) = if inbox {
            (
                crate::inbox::read(&self.root, a, &options)?,
                "mcp inbox",
                "Outbox",
            )
        } else {
            (
                crate::messages::read(&self.root, a, &options)?,
                "mcp messages",
                "Messages",
            )
        };
        for warning in &outcome.warnings {
            crate::log::warning(tag, warning);
        }
        Ok(format!(
            "Worker: {}\nHarness: {}\nStatus: {}\nTask: {}\n{}: {}\nCursor: {}\n\n{}",
            crate::util::display_safe(&a.name, false),
            crate::util::display_safe(&a.harness, false),
            crate::util::display_safe(&a.status_label(), false),
            crate::util::display_safe(&a.task, false),
            label,
            crate::util::display_safe(&outcome.path.display().to_string(), false),
            outcome.cursor.clone().unwrap_or_else(|| "null".to_string()),
            outcome.lines_json()
        ))
    }
}

fn find(root: &Path, name: &str) -> Result<registry::Worker, String> {
    registry::find(root, name)?.ok_or_else(|| {
        format!(
            "unknown worker `{}`",
            crate::util::display_safe(name, false)
        )
    })
}

/// Format a worker report with record fields treated as untrusted display
/// data. The captured pane is sanitized by the caller; `task` is free text from
/// a record and could otherwise carry terminal escapes into a client.
fn worker_text(name: &str, harness: &str, status: &str, task: &str, output: &str) -> String {
    use crate::util::display_safe;
    format!(
        "Worker: {}\nHarness: {}\nStatus: {}\nTask: {}\n\n{}",
        display_safe(name, false),
        display_safe(harness, false),
        display_safe(status, false),
        display_safe(task, false),
        output
    )
}

fn string_arg(args: Option<&Vec<(String, Value)>>, key: &str) -> Result<String, String> {
    args.and_then(|a| obj_get(a, key))
        .and_then(Value::as_str)
        .map(|s| s.to_string())
        .ok_or_else(|| format!("missing string argument `{}`", key))
}

/// Distinguish an absent optional argument from a wrongly typed one.
fn optional_string_arg(
    args: Option<&Vec<(String, Value)>>,
    key: &str,
) -> Result<Option<String>, String> {
    match args.and_then(|a| obj_get(a, key)) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(format!("argument `{}` must be a string", key)),
    }
}

/// Distinguish an absent optional integer from a wrongly typed one, the way
/// [`optional_string_arg`] does: a typo must fail, not fall back to a default.
fn optional_u64_arg(args: Option<&Vec<(String, Value)>>, key: &str) -> Result<Option<u64>, String> {
    match args.and_then(|a| obj_get(a, key)) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_u64()
            .filter(|n| *n > 0)
            .map(Some)
            .ok_or_else(|| format!("argument `{}` must be a positive integer", key)),
    }
}

/// Distinguish an absent optional boolean from a wrongly typed one.
fn optional_bool_arg(
    args: Option<&Vec<(String, Value)>>,
    key: &str,
) -> Result<Option<bool>, String> {
    match args.and_then(|a| obj_get(a, key)) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(_) => Err(format!("argument `{}` must be a boolean", key)),
    }
}

/// True when a request is one of the tools that blocks for a long time, so
/// [`Server::run`] must not wait for it before reading the next line.
fn blocks_the_loop(request: &Option<Value>) -> bool {
    let Some(value) = request.as_ref() else {
        return false;
    };
    let Some(obj) = value.as_object() else {
        return false;
    };
    if obj_get(obj, "method").and_then(Value::as_str) != Some("tools/call") {
        return false;
    }
    matches!(
        obj_get(obj, "params")
            .and_then(Value::as_object)
            .and_then(|params| obj_get(params, "name"))
            .and_then(Value::as_str),
        Some("wait_workers") | Some("spawn_team")
    )
}

/// Read one newline-terminated line from `reader`, refusing a line longer than
/// `cap` bytes.
///
/// `BufRead::lines()` grows its buffer without limit, so a peer that never
/// sends `\n` (a bug, or a hostile harness) would make the process OOM. This
/// peeks the buffered bytes, consumes only up to the first newline, and errors
/// once the pending line would cross `cap` - the trailing `\n` and a `\r` are
/// stripped the way `lines()` did. `Ok(None)` is a clean end of input.
fn read_line<R: BufRead>(reader: &mut R, cap: usize) -> std::io::Result<Option<String>> {
    let mut buf = Vec::new();
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            // End of input: a final line without a newline is still a line.
            return Ok(if buf.is_empty() {
                None
            } else {
                Some(String::from_utf8_lossy(&buf).into_owned())
            });
        }
        let take = available
            .iter()
            .position(|&b| b == b'\n')
            .map(|i| i + 1)
            .unwrap_or(available.len());
        if buf.len() + take > cap {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("input line exceeds {} bytes", cap),
            ));
        }
        let ended = available[take - 1] == b'\n';
        buf.extend_from_slice(&available[..take]);
        reader.consume(take);
        if ended {
            // Drop the trailing newline and an optional carriage return.
            if buf.last() == Some(&b'\n') {
                buf.pop();
            }
            if buf.last() == Some(&b'\r') {
                buf.pop();
            }
            return Ok(Some(String::from_utf8_lossy(&buf).into_owned()));
        }
    }
}

/// Write one response line. The lock covers body and newline together: a
/// blocking tool answering on its own thread must not slip between them.
fn write_response(response: Option<&str>) -> Result<(), String> {
    let Some(response) = response else {
        return Ok(());
    };
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    out.write_all(response.as_bytes())
        .and_then(|_| out.write_all(b"\n"))
        .and_then(|_| out.flush())
        .map_err(|e| format!("cannot write MCP output: {}", e))
}

fn obj_get<'a>(obj: &'a [(String, Value)], key: &str) -> Option<&'a Value> {
    obj.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

/// Required array argument. Returns the elements so a caller can turn each
/// one into its own object; `Value` has no generic array accessor because
/// every existing caller wanted strings.
fn array_arg<'a>(
    args: Option<&'a Vec<(String, Value)>>,
    key: &str,
) -> Result<&'a Vec<Value>, String> {
    match args.and_then(|a| obj_get(a, key)) {
        None | Some(Value::Null) => Err(format!("argument `{}` is required", key)),
        Some(Value::Array(items)) => Ok(items),
        Some(_) => Err(format!("argument `{}` must be an array", key)),
    }
}

pub use crate::registry::Json as Value;

fn success(id: Value, result: &str) -> String {
    format!(
        "{{\"jsonrpc\":\"2.0\",\"id\":{},\"result\":{}}}",
        id_json(&id),
        result
    )
}

fn error_response(id: Value, code: i32, message: &str) -> String {
    format!(
        "{{\"jsonrpc\":\"2.0\",\"id\":{},\"error\":{{\"code\":{},\"message\":{}}}}}",
        id_json(&id),
        code,
        registry::json_string(message)
    )
}

fn id_json(id: &Value) -> String {
    match id {
        Value::Number(n) => n.to_string(),
        Value::String(s) => registry::json_string(s),
        _ => "null".to_string(),
    }
}

/// Assemble a `tools/call` result envelope in one buffer.
///
/// Byte-identical to `success(id, &tool_result(text, is_error))`: the JSON-RPC
/// envelope, the content wrapper and the escaped text are pushed in order, so
/// the whole response is one allocation instead of three (`text`, the
/// `tool_result` body, the `success` envelope). The escaper still runs over
/// every byte; what disappears is the two full-size copies and the two
/// `format!` invocations.
fn tool_success(id: &Value, text: &str, is_error: bool) -> String {
    // ~text.len() + 70: the fixed envelope plus the escaped body. A body that
    // escapes longer than itself (control chars) grows the String once.
    let mut out = String::with_capacity(text.len() + 70);
    out.push_str("{\"jsonrpc\":\"2.0\",\"id\":");
    out.push_str(&id_json(id));
    out.push_str(",\"result\":{\"content\":[{\"type\":\"text\",\"text\":");
    out.push_str(&registry::json_string(text));
    out.push_str("}],\"isError\":");
    out.push_str(if is_error { "true" } else { "false" });
    out.push_str("}}");
    out
}

/// Resolve this server's policy from the worker record on the host.
///
/// `MX_TOOLS` in the worker's environment is deliberately not consulted for
/// a named worker: a worker can unset it, so trusting it would make
/// the policy a suggestion. The record is the host-side authority. An
/// unnamed server is the orchestrator's own `mx mcp` and is unrestricted.
fn policy_for(root: &Path, agent: &str) -> crate::policy::ToolPolicy {
    if agent.trim().is_empty() {
        return crate::policy::ToolPolicy::all();
    }
    match registry::find(root, agent) {
        Ok(Some(worker)) => match worker.mx_tools {
            Some(names) => crate::policy::ToolPolicy::from_names(names),
            None => crate::policy::ToolPolicy::all(),
        },
        // A record that exists but cannot be read must not widen the policy,
        // and a record deleted while the worker still runs denies everything.
        Err(_) | Ok(None) => crate::policy::ToolPolicy::from_names(Vec::<String>::new()),
    }
}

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
fn tools_json(policy: &crate::policy::ToolPolicy) -> std::sync::Arc<str> {
    use std::sync::{Arc, Mutex, OnceLock};
    static CACHE: OnceLock<Mutex<Vec<(crate::policy::ToolPolicy, Arc<str>)>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(Vec::new()));
    let mut cache = cache.lock().unwrap_or_else(|e| e.into_inner());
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

fn tools_json_uncached(policy: &crate::policy::ToolPolicy) -> String {
    // One line, no newlines: the stdio transport is line-delimited, so any
    // embedded newline makes the response unparseable for real clients.
    let spawn_description = spawn_worker_description();
    let spawn_schema = r#"{"type":"object","properties":{"name":{"type":"string","description":"Short role-based name, e.g. tests or review"},"harness":{"type":"string","description":"Configured harness name (default: general.default_harness; built-ins: claude, codex, prime, pi, omp, freepi, freebuff, fx, jcode, opencode, unharnessed)"},"task":{"type":"string","description":"What the worker must do"},"directory":{"type":"string","description":"Optional working directory"},"model":{"type":"string","description":"Model pinned on the harness command line (see list_models); omit for the harness default. Refused when the harness config has no model_args."},"mx_tools":{"type":"string","description":"Which mx tools the worker may call: all, parent-only, none, or a comma-separated list such as message_parent,read_worker. set_worker_status:self limits the status tool to the caller's own record; navigate allows mx back and mx worker open. A child can only narrow its parent policy."},"objective":{"type":"string","description":"Shared objective this worker belongs to: the text of .mx/objectives/NAME.md is folded into its brief, and list_workers can filter on it. Write one with `mx objective write NAME TEXT`."}},"required":["name","task"]}"#;
    let spawn_worker = format!(
        r#"{{"name":"spawn_worker","description":{},"inputSchema":{}}}"#,
        registry::json_string(&spawn_description),
        spawn_schema
    );
    let tools = [
        // Every argument the dispatcher accepts must appear here. A schema
        // that hid mx_tools told agents the feature was missing
        // and sent them into mx's source tree to check.
        spawn_worker.as_str(),
        r#"{"name":"spawn_team","description":"Start several workers for one objective: one call, one report naming which members were created and which were not. With max_in_flight or memory_budget_mb the members start in spec order, at most that many at once and only while their declared memory fits, and the call returns once the whole team is started or the stream times out. Use it instead of calling spawn_worker in a loop when the work is a fan-out. Every member is checked before the first session starts, so a bad name, a duplicate, an unknown harness or a Prime worker fails the whole call; a failure after that point leaves the earlier members running and says so in `failed`.","inputSchema":{"type":"object","properties":{"objective":{"type":"string","description":"Shared objective for the whole team: the text of .mx/objectives/NAME.md is folded into every member's brief. Write one with `mx objective write NAME TEXT`."},"directory":{"type":"string","description":"Working directory shared by every member (default: the project root)"},"mx_tools":{"type":"string","description":"mx tool policy for every member; a member may override it with its own narrower value"},"harness":{"type":"string","description":"Harness for every member that names none (default: general.default_harness)"},"max_in_flight":{"type":"integer","minimum":1,"description":"Start at most this many members at once; as one settles the next starts. Omitted means every member starts at once."},"memory_budget_mb":{"type":"integer","minimum":1,"description":"Merged ceiling, in MB, on the memory the running members declare. A member declares its own with memory_mb; one that declares none is assumed to cost an even share of the budget. Omitted means no memory limit."},"stream_timeout_secs":{"type":"integer","description":"How long the stream waits for a running member to settle before it stops and reports the members it never started in `deferred` (default 60, at most 120)."},"workers":{"type":"array","description":"One entry per worker","items":{"type":"object","properties":{"name":{"type":"string","description":"Short role-based name, unique inside the team"},"task":{"type":"string","description":"What this member must do"},"harness":{"type":"string","description":"Harness name (default: general.default_harness)"},"model":{"type":"string","description":"Model pinned on this member's harness command line (see list_models); omit for the harness default. Refused when the member's harness config has no model_args."},"memory_mb":{"type":"integer","description":"Memory this member declares, in MB, for the team's memory_budget_mb. Omit to be assumed an even share of the budget."},"mx_tools":{"type":"string","description":"Narrower mx tool policy for this member only"}},"required":["name","task"]}}},"required":["workers"]}}"#,
        r#"{"name":"wait_workers","description":"Wait for workers to finish, server-side, up to timeout_seconds. Use this instead of calling list_workers in a loop. names picks workers explicitly; every selector (names/objective/parent) starts with idle settling off, so a quiet model that is still running is never reported as finished.","inputSchema":{"type":"object","properties":{"names":{"type":"array","items":{"type":"string"},"description":"Worker names to wait for; omit to wait for every worker"},"objective":{"type":"string","description":"Wait for every worker of this objective, resolved on each check so a worker spawned mid-wait joins"},"parent":{"type":"string","description":"Wait for the direct children of this worker name; an empty string waits for the root workers"},"idle_settle":{"type":"boolean","description":"Treat stable terminal output as an early end to the wait after a few seconds. Defaults to false for any explicit selector (names/objective/parent), true only when no selector is given. Idle workers are reported as pending, never as finished."},"timeout_seconds":{"type":"integer","minimum":1,"maximum":120,"default":45}}}}"#,
        r#"{"name":"list_workers","description":"List mx workers with their status, harness, session and parent. Returns JSON.","inputSchema":{"type":"object","properties":{"objective":{"type":"string","description":"Keep only the workers of this shared objective"},"parent":{"type":"string","description":"Keep only the workers whose parent is this worker; use an empty string for the root workers"}}}}"#,
        r#"{"name":"list_models","description":"List the model names a harness offers, from its models_command when configured else its static models list. Pass harness, or omit it for general.default_harness. Returns JSON: {\"harness\":...,\"models\":[...]}","inputSchema":{"type":"object","properties":{"harness":{"type":"string","description":"Configured harness name; omit for the default harness"}}}}"#,
        r#"{"name":"read_worker","description":"Read an mx worker: its current terminal output, or with inbox:true the structured result lines it appended to its outbox (each line returned exactly once).","inputSchema":{"type":"object","properties":{"name":{"type":"string","description":"Worker name"},"inbox":{"type":"boolean","description":"Read the worker's OUTBOX.jsonl reports instead of its terminal"},"since":{"type":"string","description":"Optional inbox cursor from an earlier read; replays from there without advancing the stored position"},"messages":{"type":"boolean","description":"Read what you messaged this worker instead of its terminal: the message log a send appends to. Same cursor discipline as inbox"}},"required":["name"]}}"#,
        r#"{"name":"message_worker","description":"Send a message to a running mx worker session.","inputSchema":{"type":"object","properties":{"name":{"type":"string"},"message":{"type":"string"}},"required":["name","message"]}}"#,
        r#"{"name":"message_parent","description":"Send a message to the worker that spawned this session. Use it to report progress or ask a question without knowing the parent name.","inputSchema":{"type":"object","properties":{"message":{"type":"string"}},"required":["message"]}}"#,
        r#"{"name":"message_children","description":"Send one message to the workers below this session: its direct children by default, or its whole subtree with depth.","inputSchema":{"type":"object","properties":{"message":{"type":"string"},"depth":{"type":"integer","minimum":1,"description":"How many parent hops down to address; 1 is the direct children (default)"}},"required":["message"]}}"#,
        r#"{"name":"message_objective","description":"Send one message to every live worker of a scope: every worker spawned for an objective, or every direct child of one worker. The caller and its ancestors are never among the targets, so an orchestrator addressing its own team does not message itself. Fails when the scope matches no worker other than those. Reports `delivered` and `failed` lists; a dead worker fails its delivery rather than being skipped.","inputSchema":{"type":"object","properties":{"objective":{"type":"string","description":"Objective name: every live worker of this objective gets the message"},"parent":{"type":"string","description":"Worker name: every live direct child of this worker gets the message"},"message":{"type":"string"}},"required":["message"]}}"#,
        r#"{"name":"set_worker_status","description":"Update a worker status: running, waiting, done, error or paused.","inputSchema":{"type":"object","properties":{"name":{"type":"string"},"status":{"type":"string","enum":["running","waiting","done","error","paused"]}},"required":["name","status"]}}"#,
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
        r#"{"name":"report_feedback","description":"Report a problem, a missing capability or confusing behaviour to the human running mx. Use it when something is broken or when the available tools do not fit the task. Always available, even under a restricted tool policy. Store what happened and the context you had (task, files, error, what you tried); mx adds your worker, parent, project, session and harness.","inputSchema":{"type":"object","properties":{"feedback":{"type":"string","description":"What went wrong, in your own words"},"context":{"type":"string","description":"Context you had at the time: the task, the files, the exact error and what you already tried"}},"required":["feedback"]}}"#,
    );
    format!("{{\"tools\":[{}]}}", selected.join(","))
}

#[cfg(test)]
mod tests {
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
            other => panic!("tools is not an array: {:?}", other),
        };
        tools
            .iter()
            .find(|tool| {
                obj_get(tool.as_object().unwrap(), "name").and_then(Value::as_str) == Some(name)
            })
            .unwrap_or_else(|| panic!("missing tool {}", name))
    }

    fn schema<'a>(list: &'a Value, name: &str) -> &'a Value {
        obj_get(tool(list, name).as_object().unwrap(), "inputSchema").unwrap()
    }

    #[test]
    fn tools_list_matches_the_shared_tool_names() {
        let list = Value::parse(&tools_json(&crate::policy::ToolPolicy::all())).unwrap();
        let tools = match obj_get(list.as_object().unwrap(), "tools").unwrap() {
            Value::Array(items) => items,
            other => panic!("tools is not an array: {:?}", other),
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
                "spawn_worker schema lacks `{}`",
                key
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
            other => panic!("enum is not an array: {:?}", other),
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
                "wait_workers schema lacks `{}`",
                key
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
                "spawn_team schema lacks `{}`",
                key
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
                "read_worker schema lacks `{}`",
                key
            );
        }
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
            .handle_line(Value::parse("{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{}}").ok())
            .unwrap();
        assert!(init.contains("serverInfo"));
        let list = server
            .handle_line(Value::parse("{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\"}").ok())
            .unwrap();
        assert!(list.contains("spawn_worker"));
        assert!(server
            .handle_line(Value::parse("{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}").ok())
            .is_none());
    }

    #[test]
    fn initialize_negotiates_the_protocol_and_adds_instructions() {
        let mut server = Server::new(PathBuf::from("/tmp"), Config::default(), Tmux::default());
        server.policy = crate::policy::ToolPolicy::all();
        for version in PROTOCOL_VERSIONS {
            let request = format!(
                "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{{\"protocolVersion\":\"{}\"}}}}",
                version
            );
            let response = server.handle_line(Value::parse(&request).ok()).unwrap();
            assert!(response.contains(&format!("\"protocolVersion\":\"{}\"", version)));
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
            "\"protocolVersion\":\"{}\"",
            LATEST_PROTOCOL_VERSION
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
            assert_eq!(instructions, expected, "policy {}", spec);
            assert!(!instructions.contains("spawn_worker"), "policy {}", spec);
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
                "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",{}}}",
                params
            );
            let response = server.handle_line(Value::parse(&request).ok()).unwrap();
            assert!(
                response.contains("\"error\":{\"code\":-32602"),
                "{} -> {}",
                request,
                response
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
    fn restricted_policy_filters_tools_and_explains_the_policy() {
        let mut server = Server::new(PathBuf::from("/tmp"), Config::default(), Tmux::default());
        server.policy = crate::policy::ToolPolicy::parse("message_parent").unwrap();
        let list = server
            .handle_line(Value::parse("{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\"}").ok())
            .unwrap();
        assert!(list.contains("message_parent"), "{list}");
        assert!(!list.contains("spawn_worker"), "{list}");
        let init = server
            .handle_line(Value::parse("{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"initialize\",\"params\":{}}").ok())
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
        assert_eq!(read_line(&mut input, 1024).unwrap(), Some("one".to_string()));
        assert_eq!(read_line(&mut input, 1024).unwrap(), Some("two".to_string()));
        assert_eq!(read_line(&mut input, 1024).unwrap(), None);

        // A final line with no trailing newline is still a line.
        let mut input = std::io::BufReader::new(&b"tail"[..]);
        assert_eq!(read_line(&mut input, 1024).unwrap(), Some("tail".to_string()));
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
}
