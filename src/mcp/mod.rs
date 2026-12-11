//! Minimal MCP server over stdio.
//!
//! Harnesses discover mx as a native tool through their MCP support, so
//! delegation is a tool call rather than a shell command they might skip.
//!
//! The server is split into submodules: the loop and dispatch live here, the
//! tool handlers in [`tools`] and [`messaging`], the wire format in
//! [`jsonrpc`], the stdio transport in [`io`], the `tools/list` schemas in
//! [`schema`], argument extraction in [`args`], report formatting in
//! [`format`], and policy resolution in [`policy`].
pub(crate) mod args;
mod format;
mod io;
mod jsonrpc;
mod messaging;
mod policy;
mod schema;
mod tools;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_robustness;

use crate::config::Config;
use crate::registry;
use crate::tmux::Tmux;
use std::path::PathBuf;
use std::sync::mpsc;

use jsonrpc::{error_response, obj_get, success, tool_success, tool_success_structured, Value};
use schema::tools_json;
#[cfg(test)]
pub(crate) use schema::all_tools_json_for_tests;

/// MCP revisions this server can speak. The list is oldest to newest.
const PROTOCOL_VERSIONS: &[&str] = &["2024-11-05", "2025-03-26", "2025-06-18", "2025-11-25"];
const LATEST_PROTOCOL_VERSION: &str = "2025-11-25";

/// Longest input line accepted, in bytes. A line that never sees a `\n` (a
/// broken harness, or a hostile peer) would otherwise grow until the process
/// OOMs; past this cap the read is refused and the connection ends.
const MAX_LINE_BYTES: usize = 8 * 1024 * 1024;

/// Most `wait_workers`/`spawn_team` calls allowed to run on their own thread at
/// once. Each one parks a thread for up to `WAIT_WORKERS_MAX_SEC`; a harness that
/// loops those calls would otherwise exhaust threads and memory. Beyond this the
/// read loop waits for a slot (backpressure), so the thread count stays bounded.
const MAX_BLOCKING_CALLS: usize = 8;

/// Statuses accepted by the `set_worker_status` tool: every record status
/// except `killed`, which is the record of a closed session and only
/// `mx worker kill` may write. `tool_schemas_match_the_arguments_they_accept`
/// asserts the schema enum against this list.
use crate::registry::SETTABLE_STATUSES as WORKER_STATUSES;

#[derive(Clone)]
pub(crate) struct Server {
    root: PathBuf,
    cfg: Config,
    tmux: Tmux,
    /// The resolved caller (SPEC-02): pane worker, orchestrator, pane
    /// without a record, or a no-tty claim. Kept beside the legacy
    /// `agent`/`parent` strings below, which the tool handlers still read;
    /// policy and `--self` acceptance are decided from this, never from
    /// the strings alone.
    caller: crate::worker::Caller,
    /// Name of the worker owning this MCP server: the resolved worker, a
    /// `--self` declared name cross-checked against it, or a no-tty
    /// claimed name. Empty for the orchestrator and for a pane without a
    /// record.
    agent: String,
    /// The *claimed* parent of that worker: `--parent`, or `MX_PARENT`.
    /// Cross-check only, never the send target: `message_parent` resolves
    /// the target from the caller's record parent at call time (T2, as the
    /// CLI gate does for `send`, ID-06) and refuses a non-empty claim that
    /// diverges from it.
    parent: String,
    /// mx tools this worker may call, resolved from the caller's record by
    /// `policy_for_caller` - never from `MX_TOOLS`.
    policy: crate::policy::ToolPolicy,
}

impl Server {
    pub(crate) fn new(root: PathBuf, cfg: Config, tmux: Tmux) -> Server {
        // The pane (or controlling pty) is the authority, not MX_AGENT: a
        // worker can unset the environment, and a blank identity used to mean
        // "orchestrator" with every tool allowed. `resolve_caller` reads the
        // tmux session first and only falls back to the environment when the
        // process has no terminal at all; a pane with no record resolves to
        // the sentinel and gets the empty policy, never `all()` (ID-03).
        let caller = crate::worker::resolve_caller(&root);
        // DEC-C (ID-04): a no-tty server with no identity claim is the
        // orchestrator's own `mx mcp` and keeps every tool - but never
        // silently. Warn once here, at startup; `initialize` repeats it.
        if caller.is_unresolved_no_tty() {
            crate::log::warning(
                "mcp",
                "mx mcp: caller identity unresolved (no controlling tty, no MX_AGENT/MX_WORKER); treated as the orchestrator with every tool allowed",
            );
        }
        let agent = match &caller {
            crate::worker::Caller::Worker { name, .. } => name.clone(),
            crate::worker::Caller::NoTty { env_name } => env_name.clone().unwrap_or_default(),
            crate::worker::Caller::Orchestrator
            | crate::worker::Caller::PaneWithoutRecord { .. } => String::new(),
        };
        // Claimed parent only (see the field): a worker relaunching this
        // server can forge `MX_PARENT`, so it must never become a target.
        let parent = std::env::var("MX_PARENT").unwrap_or_default();
        let policy = policy::policy_for_caller(&root, &caller);
        Server {
            root,
            cfg,
            tmux,
            caller,
            agent,
            parent,
            policy,
        }
    }

    /// `Server::new` with the claimed parent taken from `--parent` argv
    /// instead of `MX_PARENT`, for dispatch when the flag is present
    /// without `--self`. The claim is stored exactly like the environment
    /// one — as a cross-check for `message_parent`, never as its target —
    /// so a forged flag is refused by name at send time instead of being
    /// silently dropped here.
    pub(crate) fn new_with_claimed_parent(
        root: PathBuf,
        cfg: Config,
        tmux: Tmux,
        claimed_parent: String,
    ) -> Server {
        let mut server = Server::new(root, cfg, tmux);
        server.parent = claimed_parent;
        server
    }

    /// Build a server that already knows its owning worker, for hosts that do
    /// not forward the worker environment to MCP children.
    ///
    /// `self_name` is the worker running this server; `parent_name` is the
    /// *claimed* parent (the actual target is resolved from this worker's
    /// record at call time — see the `parent` field). Mixing them made
    /// `message_parent` self-send.
    ///
    /// The declared name is never taken on trust: it is cross-checked against
    /// the process's real identity, resolved the same way the CLI gate
    /// resolves it (pane tty first, then the worker environment). A worker
    /// relaunching mx as an MCP server with `--self` of a richer name used to
    /// inherit that name's policy — the one escalation an argv flag could
    /// carry. A process with no resolvable identity is refused too: `--self`
    /// is written only by mx's own spawn wiring inside the worker's session,
    /// where the pane tty resolves the caller.
    pub(crate) fn with_identity(
        root: PathBuf,
        cfg: Config,
        tmux: Tmux,
        self_name: &str,
        parent_name: String,
    ) -> Result<Server, String> {
        let declared = self_name.trim();
        let caller = crate::worker::resolve_caller(&root);
        // Accepted only for a resolved worker matching the declaration:
        // a pane worker (the Codex case - no env reaches the MCP child, but
        // the pane tty survives), or a no-tty claimed name a record backs
        // (the documented env fallback). Everything else refuses, keeping
        // the bare `--self` refusal: a claimed name with no record, a pane
        // without a record, the orchestrator, and no-tty with no claim.
        let (mismatch, seen) = match &caller {
            crate::worker::Caller::Worker { name, .. } => (
                name != declared,
                format!(
                    "this process resolves to `{}`",
                    crate::util::display_safe(name, false)
                ),
            ),
            crate::worker::Caller::NoTty { env_name: Some(name) }
                if caller.effective_worker_name(&root).is_some() =>
            {
                (
                    name != declared,
                    format!(
                        "this process resolves to `{}`",
                        crate::util::display_safe(name, false)
                    ),
                )
            }
            crate::worker::Caller::NoTty { env_name: Some(name) } => (
                true,
                format!(
                    "this process resolves to `{}` by MX_AGENT/MX_WORKER but that worker has no record",
                    crate::util::display_safe(name, false)
                ),
            ),
            crate::worker::Caller::PaneWithoutRecord { session, .. } => (
                true,
                format!(
                    "this process runs on tmux pane `{}` but has no worker record for that session; it has no worker identity to declare",
                    crate::util::display_safe(session, false)
                ),
            ),
            crate::worker::Caller::Orchestrator
            | crate::worker::Caller::NoTty { env_name: None } => (
                true,
                "this process has no worker identity (no pane tty, no MX_AGENT)".to_string(),
            ),
        };
        if mismatch {
            return Err(format!(
                "refusing `--self {}`: {} — the flag is only for the MCP child mx spawns inside that worker's session",
                crate::util::display_safe(declared, false),
                seen
            ));
        }
        Ok(Server {
            policy: policy::policy_for_caller(&root, &caller),
            root,
            cfg,
            tmux,
            caller,
            agent: declared.to_string(),
            parent: parent_name,
        })
    }

    pub(crate) fn run(&mut self) -> Result<(), String> {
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
            let line = match io::read_line(&mut input, MAX_LINE_BYTES) {
                Ok(Some(line)) => line,
                Ok(None) => break,
                Err(err) => return Err(format!("cannot read MCP input: {err}")),
            };
            if line.trim().is_empty() {
                continue;
            }
            // Parse once: the same `Value` feeds both the blocking decision
            // and the handler, so a request is no longer parsed twice.
            let request = Value::parse(&line).ok();
            if io::blocks_the_loop(request.as_ref()) {
                // Take a slot before spawning; this parks the loop when the
                // in-flight blocking calls are already at the cap.
                if slots_rx.recv().is_err() {
                    break;
                }
                let mut server = self.clone();
                let slots_tx = slots_tx.clone();
                blocking.push(std::thread::spawn(move || {
                    let response = server.handle_line(request);
                    if let Err(err) = io::write_response(response.as_deref()) {
                        crate::log::error("mcp", &err);
                    }
                    // Return the slot so the next blocking call may proceed.
                    let _ = slots_tx.send(());
                }));
                continue;
            }
            let response = self.handle_line(request);
            io::write_response(response.as_deref())?;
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
        let Some(request) = request else {
            return Some(error_response(&Value::Null, -32700, "parse error"));
        };
        let Some(obj) = request.as_object() else {
            // A non-object request is malformed JSON-RPC, not a notification:
            // answer so a waiting client does not hang.
            return Some(error_response(&Value::Null, -32600, "invalid request"));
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
            return Some(error_response(&Value::Null, -32600, "invalid request"));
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
                let mut instructions = if self.policy.is_unrestricted() {
                    format!("The mx worker tools are available in this session: {available}.")
                } else {
                    format!("This worker may call only these mx tools: {available}.")
                };
                if self.caller.is_unresolved_no_tty() {
                    instructions.push_str(
                        " This process has no resolved worker identity (no controlling tty, no MX_AGENT/MX_WORKER); it is treated as the orchestrator and the startup was logged as identity-unresolved.",
                    );
                }
                Some(success(
                    &id,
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
                Some(success(&id, &payload))
            }
            "tools/call" => {
                let Some(params) = obj_get(obj, "params").and_then(Value::as_object) else {
                    return Some(error_response(
                        &id,
                        -32602,
                        &format!(
                            "invalid params: tools/call requires an object; {}",
                            crate::policy::DenialCode::InvalidArgs.line(
                                "send `params` as an object with a string `name` and an `arguments` object when the tool takes arguments"
                            )
                        ),
                    ));
                };
                let Some(name) = obj_get(params, "name").and_then(Value::as_str) else {
                    return Some(error_response(
                        &id,
                        -32602,
                        &format!(
                            "invalid params: tools/call requires a string name; {}",
                            crate::policy::DenialCode::InvalidArgs.line(
                                "send `params.name` as a non-empty string naming one of the tools listed by `tools/list`"
                            )
                        ),
                    ));
                };
                if name.is_empty() {
                    return Some(error_response(
                        &id,
                        -32602,
                        &format!(
                            "invalid params: tools/call requires a non-empty name; {}",
                            crate::policy::DenialCode::InvalidArgs.line(
                                "send `params.name` as a non-empty string naming one of the tools listed by `tools/list`"
                            )
                        ),
                    ));
                }
                let args = match obj_get(params, "arguments") {
                    None | Some(Value::Null) => None,
                    Some(Value::Object(items)) => Some(items.as_slice()),
                    Some(_) => {
                        return Some(error_response(
                            &id,
                            -32602,
                            &format!(
                                "invalid params: arguments must be an object; {}",
                                crate::policy::DenialCode::InvalidArgs.line(
                                    "send `params.arguments` as an object, or omit it when the tool takes no arguments"
                                )
                            ),
                        ))
                    }
                };
                let result = self.call_tool(name, args);
                Some(match result {
                    Ok((text, structured)) => match structured {
                        Some(s) => tool_success_structured(&id, &text, &s, false),
                        None => tool_success(&id, &text, false),
                    },
                    Err(failure) => {
                        // A tool error reaches the harness as text, where it is
                        // easy for a model to swallow. The log is where the
                        // next session finds what actually went wrong.
                        let ToolFailure { text, structured } = failure;
                        crate::log::error(&format!("mcp {name}"), &text);
                        // A failure that built a structuredContent (today:
                        // a timed-out or disappeared `wait_workers`, an
                        // `isError:true` by T8 parity) keeps it on the
                        // error path too; every other tool's error stays
                        // the plain text result it always was.
                        match structured {
                            Some(structured) => {
                                tool_success_structured(&id, &text, &structured, true)
                            }
                            None => tool_success(&id, &text, true),
                        }
                    }
                })
            }
            "ping" => Some(success(&id, "{}")),
            _ => Some(error_response(&id, -32601, "method not found")),
        }
    }

    fn call_tool(
        &mut self,
        name: &str,
        args: Option<&[(String, Value)]>,
    ) -> Result<(String, Option<String>), ToolFailure> {
        // The feedback box is a safety valve: even a `none` worker must be able
        // to say that something is broken. It is served before the allowlist,
        // and `tools/list` advertises it for every policy for the same reason.
        if name == crate::mcpconfig::FEEDBACK_TOOL {
            // The feedback box keeps its pre-policy path, but not a free
            // pass on field names: the gate the other tools meet after the
            // policy check runs here instead, before the handler.
            args::validate_tool_args(name, args).map_err(invalid_args_refusal)?;
            return self
                .report_feedback(args)
                .map(|t| (t, None))
                .map_err(ToolFailure::from);
        }
        // The allowlist is enforced here, not only in `tools/list`: a harness
        // or script that calls a hidden tool by name must be refused.
        if !self.policy.allows(name) {
            // A denial that only says "no" is a dead end the model retries.
            // The policy names what the caller may do instead - the allowlist,
            // and the completion channel when the policy keeps it - so the
            // refusal reads as a redirect.
            return Err(ToolFailure::from(match self.policy.denial_refusal(name) {
                Some((code, hint)) => {
                    format!(
                        "tool {name} is not available to this worker; {}",
                        code.line(&hint)
                    )
                }
                None => format!("tool {name} is not available to this worker"),
            }));
        }
        // Strict fields (T9): after the policy check, reject any argument
        // the served `additionalProperties:false` schema does not declare,
        // so a typo'd optional fails by name instead of being silently
        // ignored. An unknown tool has no table entry and keeps the
        // `unknown tool` error from the dispatch below.
        args::validate_tool_args(name, args).map_err(invalid_args_refusal)?;
        // `set_worker_status:self` is policy too, so its refusal is coded
        // here at the gate — the same segment the CLI gate prints. The
        // handler in `messaging.rs` keeps its own guard for direct
        // dispatch; through `call_tool` this check fires first. A
        // missing/non-string `name` falls through to the handler's own
        // `missing string argument` error, unchanged.
        if name == "set_worker_status" && self.policy.status_self_only() {
            let target = args
                .and_then(|a| obj_get(a, "name"))
                .and_then(Value::as_str);
            if target.is_some_and(|target| target != self.agent) {
                return Err(ToolFailure::from(crate::policy::status_self_denial()));
            }
        }
        // `wait_workers` is the one handler whose *error* also carries a
        // structuredContent (a timed-out or disappeared wait is
        // `isError:true` by T8 parity, and A1-5 gives it the same
        // structured buckets as a success): its result already is the
        // `(text, structured)` pair on both paths, so it returns directly
        // here -- after the policy and strict-args gates above, exactly
        // as its dispatch arm did.
        if name == "wait_workers" {
            return self.wait_workers(args);
        }
        // One thin arm per tool: each handler is the verbatim body of the old
        // match arm, so the JSON, error codes and side effects are unchanged.
        // The three data tools already return JSON text; serve it as
        // structuredContent too (the text block stays for old clients).
        // Those arms keep plain `String` errors, converted to
        // [`ToolFailure`] once below, so their errors are unchanged.
        let result: Result<(String, Option<String>), String> = match name {
            "spawn_worker" => self.spawn_worker(args).map(|t| (t, None)),
            "spawn_team" => self.spawn_team(args).map(json_structured),
            "list_workers" => self.list_workers(args).map(json_structured),
            "list_models" => self.list_models(args).map(json_structured),
            "read_worker" => self.read_worker(args),
            "message_worker" => self.message_worker(args).map(|t| (t, None)),
            "message_parent" => self.message_parent(args).map(|t| (t, None)),
            "message_children" => self.message_children(args).map(|t| (t, None)),
            "message_objective" => self.message_objective(args).map(|t| (t, None)),
            "set_worker_status" => self.set_worker_status(args).map(|t| (t, None)),
            other => Err(format!(
                "unknown tool `{other}`; {}",
                crate::policy::DenialCode::UnknownTool.line("call a tool named in `tools/list`")
            )),
        };
        result.map_err(ToolFailure::from)
    }
}

/// Wrap a strict-args rejection (`args::validate_tool_args`) in the
/// shared `[invalid_args]` segment: the historical detail stays first
/// (it already names the offending field and any `did you mean`
/// suggestion), the code and the corrected call shape follow.
fn invalid_args_refusal(mut detail: String) -> String {
    detail.push_str("; ");
    detail.push_str(
        &crate::policy::DenialCode::InvalidArgs
            .line("retry with only the arguments declared for this tool in `tools/list`"),
    );
    detail
}

/// One tool-call failure: the text every tool error already carried,
/// plus a `structuredContent` for the failures that built one (`None`
/// for all of them today except `wait_workers`). The `?` conversions
/// inside `call_tool` and its handlers turn their plain `String`
/// errors into this type through the `From` impl, so no other tool's
/// error text or shape changes; only `wait_workers` constructs the
/// `Some` form, through [`ToolFailure::with_structured`].
pub(super) struct ToolFailure {
    pub(super) text: String,
    pub(super) structured: Option<String>,
}

impl ToolFailure {
    pub(super) fn with_structured(text: String, structured: String) -> ToolFailure {
        ToolFailure {
            text,
            structured: Some(structured),
        }
    }
}

impl From<String> for ToolFailure {
    fn from(text: String) -> ToolFailure {
        ToolFailure {
            text,
            structured: None,
        }
    }
}

/// Pair a JSON text with itself as structured content.
fn json_structured(text: String) -> (String, Option<String>) {
    let structured = text.clone();
    (text, Some(structured))
}

// Only the test build calls this (via `crate::mcp::spawn_worker_description`),
// so the re-export only exists there.
#[cfg(test)]
pub(crate) use schema::spawn_worker_description;
