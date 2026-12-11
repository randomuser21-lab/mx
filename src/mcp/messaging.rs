//! Tool handlers for messaging workers, setting status, waiting and feedback.
//!
//! Each method is one arm of [`Server::call_tool`](super::Server::call_tool);
//! the bodies are the verbatim handlers from the old single-file server.
use super::args::{optional_bool_arg, optional_string_arg, optional_u64_arg, string_arg};
use super::format::find;
use super::jsonrpc::{obj_get, Value};
use super::{Server, ToolFailure, WORKER_STATUSES};
use crate::worker;

impl Server {
    pub(super) fn message_worker(
        &self,
        args: Option<&[(String, Value)]>,
    ) -> Result<String, String> {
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

    pub(super) fn message_parent(
        &self,
        args: Option<&[(String, Value)]>,
    ) -> Result<String, String> {
        let message = string_arg(args, "message")?;
        if message.trim().is_empty() {
            return Err("argument `message` must not be empty".to_string());
        }
        // The target is the record parent of the resolved caller, read
        // fresh here — never the claimed parent (`--parent`/`MX_PARENT`)
        // snapshotted at server start (T2; comm01/comm02/comm04). That
        // claim is forgeable by a worker relaunching its own MCP server,
        // and using it verbatim let a `parent-only` worker send to any
        // live worker. It now serves only as a cross-check: a non-empty
        // claim diverging from the record parent is an explicit refusal
        // and nothing is sent, to the claim or to the record parent. An
        // empty claim asserts nothing (a harness that did not forward
        // the environment), so the record parent is used as-is — the
        // same authority the CLI `send` gate classifies by (ID-06).
        let Some(caller_name) = self.caller.effective_worker_name(&self.root) else {
            return Err("this worker has no distinct parent".to_string());
        };
        let record_parent = match crate::registry::find(&self.root, &caller_name) {
            Ok(Some(record)) => record.parent.to_string(),
            _ => return Err("this worker has no distinct parent".to_string()),
        };
        if !self.parent.is_empty() && self.parent != record_parent {
            return Err(format!(
                "refusing to message a parent: claimed parent `{}` does not match the record parent `{}` of `{}` \u{2014} no message sent",
                crate::util::display_safe(&self.parent, false),
                crate::util::display_safe(&record_parent, false),
                crate::util::display_safe(&caller_name, false)
            ));
        }
        if record_parent.is_empty() || record_parent == caller_name || record_parent == self.agent {
            return Err("this worker has no distinct parent".to_string());
        }
        let parent = record_parent;
        let a = find(&self.root, &parent)?;
        if !crate::worker::tmux_for(&a).session_live(&a.session) {
            return Err(format!(
                "parent `{}` is not running",
                crate::util::display_safe(&parent, false)
            ));
        }
        worker::send_as(&self.root, &parent, &caller_name, &message)?;
        Ok(format!(
            "Message sent to parent `{}`.",
            crate::util::display_safe(&parent, false)
        ))
    }

    pub(super) fn message_children(
        &self,
        args: Option<&[(String, Value)]>,
    ) -> Result<String, String> {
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
        if depth > 32 {
            return Err("argument `depth` must be at most 32".to_string());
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

    pub(super) fn message_objective(
        &self,
        args: Option<&[(String, Value)]>,
    ) -> Result<String, String> {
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

    pub(super) fn set_worker_status(
        &self,
        args: Option<&[(String, Value)]>,
    ) -> Result<String, String> {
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
        let agent = worker::set_status(&self.root, &name, &status)?;
        // Only the persisted record may be affirmed, exactly as on the
        // CLI `worker status` path: when `set_status` could only queue
        // the report in the status channel, the returned record carries
        // the requested status in memory while the host merge may still
        // refuse it. Re-read the record and say "queued" until the
        // merge has actually landed.
        match crate::registry::find(&self.root, &name) {
            Ok(Some(record)) if &*record.status == status.as_str() => Ok(format!(
                "{} is now {}.",
                crate::util::display_safe(&record.name, false),
                crate::util::display_safe(&record.status, false)
            )),
            _ => Ok(format!(
                "{} status {} queued, not yet applied to the record.",
                crate::util::display_safe(&agent.name, false),
                crate::util::display_safe(&agent.status, false)
            )),
        }
    }

    pub(super) fn wait_workers(
        &self,
        args: Option<&[(String, Value)]>,
    ) -> Result<(String, Option<String>), ToolFailure> {
        let timeout = optional_u64_arg(args, "timeout_seconds")?
            .unwrap_or(45)
            .clamp(1, crate::mcpconfig::WAIT_WORKERS_MAX_SEC);
        let names: Option<Vec<String>> = match args.and_then(|a| obj_get(a, "names")) {
            Some(Value::Null) | None => None,
            Some(v) => Some(
                v.as_array_strings()
                    .ok_or_else(|| "argument `names` must be a string array".to_string())?,
            ),
        };
        let objective = optional_string_arg(args, "objective")?.unwrap_or_default();
        let parent = optional_string_arg(args, "parent")?;
        // A scoped wait never settles on idle output on its own: a
        // wave join that reads quiet as done reports a whole team
        // finished when only the quiet half stopped talking. An
        // explicit name list is a scope as well: a model that is
        // loading or thinking without printing is still running.
        let has_names = names.as_ref().is_some_and(|n| !n.is_empty());
        let scoped = has_names || !objective.trim().is_empty() || parent.is_some();
        let idle_settle = optional_bool_arg(args, "idle_settle")?.unwrap_or(!scoped);
        let outcome = crate::worker::wait(
            &self.root,
            &crate::worker::WaitRequest {
                names,
                objective,
                parent,
                idle_settle,
                timeout_secs: timeout,
            },
        )?;
        // Parity with the CLI exit code (T8): a wait that timed out
        // with work still unfinished, or whose watched worker
        // disappeared mid-wait, is a tool error carrying the same
        // report text the CLI prints before exiting 1 — never a
        // quiet `isError:false` success. An idle-settled wait and a
        // wedged pane under `errors:` end the wait under the
        // caller's own rule and stay successes here exactly as the
        // CLI exits 0 for them (`timed_out`/`disappeared` are unset).
        //
        // A1-5: the report text is unchanged on both paths, and the
        // structured buckets ride along either way -- as the success
        // value's structuredContent, or, for the timeout /
        // disappearance these branches keep as errors, inside the
        // `ToolFailure` so the error result carries them too.
        let structured = outcome.to_json_with(self.wait_next_action(&outcome).as_deref());
        if outcome.timed_out || !outcome.disappeared.is_empty() {
            return Err(ToolFailure::with_structured(outcome.report, structured));
        }
        Ok((outcome.report, Some(structured)))
    }

    /// The `next_action` object for a wait that did not complete
    /// (timed out, or a watched worker disappeared): `None` on every
    /// other outcome, so a finished / idle-settled / wedged report
    /// carries no suggestion. The suggested tool is filtered by this
    /// caller's policy, first match wins:
    ///
    /// 1. `list_workers` with no arguments -- see the current fleet
    ///    (who is still running, who is gone);
    /// 2. `read_worker` for the first disappeared, else still-pending,
    ///    worker -- inspect that one worker;
    /// 3. `wait_workers` for the still-pending names -- keep waiting
    ///    (only when names are still pending: re-waiting on a
    ///    disappeared name would only earn the unknown-worker error).
    ///
    /// The caller always allows `wait_workers` (it just called it), so
    /// a timed-out wait always gets an action; a disappearance with
    /// nothing left pending and neither read tool allowed gets `None`
    /// rather than a suggestion that cannot be called or cannot work.
    fn wait_next_action(&self, outcome: &crate::worker::WaitOutcome) -> Option<String> {
        if !outcome.timed_out && outcome.disappeared.is_empty() {
            return None;
        }
        let situation = match (outcome.disappeared.is_empty(), outcome.pending.is_empty()) {
            (true, true) => "the wait did not complete".to_string(),
            (true, false) => format!(
                "worker(s) {} are still pending at the timeout",
                outcome.pending.join(", ")
            ),
            (false, true) => format!(
                "worker(s) {} disappeared during the wait",
                outcome.disappeared.join(", ")
            ),
            (false, false) => format!(
                "worker(s) {} disappeared during the wait and worker(s) {} are still pending at the timeout",
                outcome.disappeared.join(", "),
                outcome.pending.join(", ")
            ),
        };
        let build = |tool: &str, args: &str, reason: String| {
            let mut out = String::from("{\"tool\":");
            out.push_str(&crate::registry::json_string(tool));
            out.push_str(",\"args\":");
            out.push_str(args);
            out.push_str(",\"reason\":");
            out.push_str(&crate::registry::json_string(&reason));
            out.push('}');
            out
        };
        if self.policy.allows("list_workers") {
            return Some(build(
                "list_workers",
                "{}",
                format!("{situation}; call list_workers to see the current workers"),
            ));
        }
        if self.policy.allows("read_worker") {
            if let Some(name) = outcome
                .disappeared
                .first()
                .or_else(|| outcome.pending.first())
                .or_else(|| outcome.pending_approval.first())
            {
                let mut args = String::from("{\"name\":");
                args.push_str(&crate::registry::json_string(name));
                args.push('}');
                return Some(build(
                    "read_worker",
                    &args,
                    format!("{situation}; call read_worker to inspect {name}"),
                ));
            }
        }
        if self.policy.allows("wait_workers") && !outcome.pending.is_empty() {
            let names = outcome
                .pending
                .iter()
                .map(|name| crate::registry::json_string(name))
                .collect::<Vec<_>>()
                .join(",");
            let mut args = String::from("{\"names\":[");
            args.push_str(&names);
            args.push_str("],\"timeout_seconds\":45}");
            return Some(build(
                "wait_workers",
                &args,
                format!("{situation}; call wait_workers to keep waiting for the pending workers"),
            ));
        }
        None
    }

    /// Append one report to the machine-wide feedback box. The context is
    /// whatever the agent chose to include; the identity is mx's, so the human
    /// reading the box knows which worker and project to look at.
    pub(super) fn report_feedback(
        &self,
        args: Option<&[(String, Value)]>,
    ) -> Result<String, String> {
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
        let entry = crate::feedback::new(&self.root, &feedback, &context);
        crate::feedback::append(&file, &entry)?;
        Ok(format!(
            "Feedback saved to {}. It is kept on this machine, not in the project.",
            file.display()
        ))
    }
}
