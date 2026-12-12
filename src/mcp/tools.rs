//! Tool handlers for spawning, listing and reading workers.
//!
//! Each method is one arm of [`Server::call_tool`](super::Server::call_tool);
//! the bodies are the verbatim handlers from the old single-file server, so the
//! JSON, error codes and side effects are unchanged.
use std::fmt::Write as _;
use super::args::{
    array_arg, optional_bool_arg, optional_string_arg, optional_u64_arg, push_opt, string_arg,
};
use super::format::{find, worker_header, worker_text};
use super::jsonrpc::{obj_get, Value};
use super::Server;
use crate::registry;
use crate::worker::{self, SpawnRequest};
use std::collections::BTreeMap;
use std::path::PathBuf;

impl Server {
    pub(super) fn spawn_worker(&self, args: Option<&[(String, Value)]>) -> Result<String, String> {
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
            &SpawnRequest {
                name: agent_name,
                harness,
                task,
                dir,
                resume: false,
                fresh: false,
                created: None,
                incarnation: None,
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
                mx_tools,
                objective,
                model,
                memory_mb: None,
                // Parity with CLI `spawn`: the config default decides, not
                // a hard-coded launch. A 0 timeout lets the worker resolve
                // `general.approve_timeout_secs`, as the CLI path does.
                pending: self.cfg.general.default_approve,
                approve_timeout_secs: 0,
            },
        )?;
        // Machine-readable summary appended after the prose below, in
        // the `spawn_team` shape (`TeamSpawned::to_json`): `warnings` is
        // always present -- an empty array when the spawn produced none,
        // exactly as a team that started everyone does -- and each entry
        // is a `{"name":...,"warning":...}` object. The single worker's
        // name is repeated in every entry so a reader can use the same
        // parsing for both tools. The prose sentences are unchanged and
        // stay first, so existing text consumers keep their lines; the
        // trailing object is the additive structured part. For a pending
        // worker the prose still does not name a session (see below);
        // the object's `status` field is what tells a parser that no
        // session was launched yet.
        let warnings: Vec<String> = spawned
            .warnings
            .iter()
            .map(|warning| {
                format!(
                    "{{\"name\":{},\"warning\":{}}}",
                    registry::json_string(&spawned.agent.name),
                    registry::json_string(warning)
                )
            })
            .collect();
        let report = format!(
            "{{\"name\":{},\"session\":{},\"harness\":{},\"status\":{},\"warnings\":[{}]}}",
            registry::json_string(&spawned.agent.name),
            registry::json_string(&spawned.agent.session),
            registry::json_string(&spawned.agent.harness),
            registry::json_string(&spawned.agent.status),
            warnings.join(",")
        );
        let parent_label = if self.agent.is_empty() {
            "the orchestrator".to_string()
        } else {
            crate::util::display_safe(&self.agent, false)
        };
        // A pending worker has no session yet: naming one would promise a
        // launch the config explicitly deferred (CLI `spawn` prints the
        // same pending line).
        if &*spawned.agent.status == "pending" {
            return Ok(format!(
                "Recorded `{}` as pending approval using {}. It appears under {} in the dashboard; approve with: mx worker approve {} {}",
                crate::util::display_safe(&spawned.agent.name, false),
                spawned.agent.harness,
                parent_label,
                crate::util::display_safe(&spawned.agent.name, false),
                report
            ));
        }
        Ok(format!(
            "Started `{}` in session {} using {}. It appears under {} in the dashboard. {}",
            crate::util::display_safe(&spawned.agent.name, false),
            spawned.agent.session,
            spawned.agent.harness,
            parent_label,
            report
        ))
    }

    pub(super) fn spawn_team(&self, args: Option<&[(String, Value)]>) -> Result<String, String> {
        let workers = array_arg(args, "workers")?;
        let mut object = Vec::new();
        for key in ["objective", "directory", "mx_tools", "harness"] {
            push_opt(&mut object, args, key);
        }
        object.push(("workers".to_string(), Value::Array(workers.to_vec())));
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
                        return Err(format!("argument `{label}` must be a positive integer"));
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
        let spec = worker::team_spec_from_json(&Value::Object(object))?;
        let parent = if self.agent.is_empty() {
            None
        } else {
            Some(self.agent.clone())
        };
        // Copy the budget out before `requests` consumes the spec.
        let budget = spec.budget;
        let mut requests = spec.requests(parent.as_deref(), &self.cfg.general.default_harness);
        // Parity with CLI `spawn`/`spawn-team`: `TeamSpec::requests` leaves
        // `pending` at the `SpawnRequest` default (`false`), so apply the
        // config default on this surface too instead of launching members
        // a `default_approve` project meant to hold.
        for request in &mut requests {
            request.pending = self.cfg.general.default_approve;
        }
        // Streaming orders running members by slot and settle; pending
        // records hold neither and never settle, so a streamed pending
        // team would stall on the settle wait and defer its tail. With
        // approval pending, recording every member at once is the spawn.
        let budget = if self.cfg.general.default_approve {
            worker::StreamBudget::default()
        } else {
            budget
        };
        let team = worker::spawn_team(&self.root, &self.cfg, &self.tmux, requests, budget)?;
        Ok(team.to_json())
    }

    pub(super) fn list_workers(&self, args: Option<&[(String, Value)]>) -> Result<String, String> {
        // `view` selects the per-record serializer; the default (`full`)
        // is the pre-existing presentation, field for field. An unknown
        // value is a named argument error, never a silent fallback.
        let view = optional_string_arg(args, "view")?;
        let compact = match view.as_deref() {
            None | Some("full") => false,
            Some("compact") => true,
            Some(other) => {
                return Err(format!(
                    "invalid argument `view`: expected `full` or `compact`, got `{}`",
                    crate::util::display_safe(other, false)
                ));
            }
        };
        let objective = optional_string_arg(args, "objective")?;
        let parent = optional_string_arg(args, "parent")?;
        // Bound the response: a 300-worker team must not blow an agent's context.
        // `count` is the total after filtering; `workers` is capped at `limit`.
        let limit = optional_u64_arg(args, "limit")?
            .unwrap_or(200)
            .min(1000) as usize;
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
        // Truncate before the refresh: `refresh_statuses` only mutates
        // status in place, so dropping the tail first avoids a tmux probe
        // for every worker the caller will never see. `count` still
        // reports the pre-truncate total.
        let total = workers.len();
        let truncated = total > limit;
        workers.truncate(limit);
        // Same status calculation as `mx worker list --json`. A
        // tmux-only copy reported a Prime worker as exited when its
        // daemon session was still working. The MCP answer carries no
        // warning field, so a refresh warning is logged where `mx log`
        // and the next session can find it.
        let (warning, _) =
            worker::refresh_statuses(&self.root, Some(&self.cfg), &mut workers, false);
        if let Some(warning) = warning {
            crate::log::warning("mcp list_workers", &warning);
        }
        // Fleet counters over the workers actually returned, after the
        // refresh above mutated their status/health in place. They are
        // labelled `post_refresh_returned` (see `counts_basis` below)
        // because refresh intentionally runs only on the truncated slice:
        // refreshing the tail solely to count it would defeat the
        // truncate-before-refresh above. When `truncated` is false the
        // returned slice is the whole objective/parent-filtered set, so
        // the counters are exactly the filtered counts; `count` remains
        // the filtered total either way. Keys are the presentation words
        // (`status_label()` / `health.as_str()`), sorted by BTreeMap so
        // the output is deterministic.
        let mut by_status: BTreeMap<&str, usize> = BTreeMap::new();
        let mut by_health: BTreeMap<&str, usize> = BTreeMap::new();
        for worker in &workers {
            *by_status.entry(worker.status_label()).or_insert(0) += 1;
            *by_health.entry(worker.health.as_str()).or_insert(0) += 1;
        }
        let mut by_status_json = String::from("{");
        for (i, (key, count)) in by_status.iter().enumerate() {
            if i > 0 {
                by_status_json.push(',');
            }
            by_status_json.push_str(&registry::json_string(key));
            by_status_json.push(':');
            by_status_json.push_str(&count.to_string());
        }
        by_status_json.push('}');
        let mut by_health_json = String::from("{");
        for (i, (key, count)) in by_health.iter().enumerate() {
            if i > 0 {
                by_health_json.push(',');
            }
            by_health_json.push_str(&registry::json_string(key));
            by_health_json.push(':');
            by_health_json.push_str(&count.to_string());
        }
        by_health_json.push('}');
        // Per-record serializer: `full` keeps every CLI presentation field
        // (see `to_json_line_mcp`, which only appends `health_reason` /
        // `attention`), `compact` drops the long repeated fields (see
        // `to_json_line_compact`). One line per worker streamed straight
        // into the response buffer, as before.
        let mut out = String::from("{\"calling_agent\":");
        out.push_str(&registry::json_string(if self.agent.is_empty() {
            "orchestrator"
        } else {
            &self.agent
        }));
        out.push_str(",\"parent\":");
        out.push_str(&registry::json_string(&self.parent));
        out.push_str(",\"count\":");
        out.push_str(&total.to_string());
        out.push_str(",\"truncated\":");
        out.push_str(if truncated { "true" } else { "false" });
        out.push_str(",\"view\":");
        out.push_str(&registry::json_string(if compact {
            "compact"
        } else {
            "full"
        }));
        out.push_str(",\"by_status\":");
        out.push_str(&by_status_json);
        out.push_str(",\"by_health\":");
        out.push_str(&by_health_json);
        out.push_str(",\"counts_basis\":\"post_refresh_returned\"");
        out.push_str(",\"workers\":[");
        for (i, worker) in workers.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str(&if compact {
                registry::to_json_line_compact(worker)
            } else {
                registry::to_json_line_mcp(worker)
            });
        }
        out.push(']');
        // Additive `next_action` (A1-2, bounded to list/read): present
        // only on a hard state and only when the suggested tool is one
        // this caller's policy allows. Absent entirely on a healthy
        // fleet, so the JSON above stays byte-identical then. Both the
        // text content and structuredContent carry it, because
        // `list_workers` is served through `json_structured`.
        if let Some(next_action) =
            self.list_next_action(&workers, objective.as_deref(), parent.as_deref())
        {
            out.push_str(",\"next_action\":");
            out.push_str(&next_action);
        }
        out.push('}');
        Ok(out)
    }

    /// The `next_action` for a `list_workers` reply (A1-2, list/read
    /// perimeter only), or `None` when no returned record is in a hard
    /// state the caller may act on.
    ///
    /// One suggestion per reply, picked by descending urgency (within a
    /// class, the first returned record wins):
    ///
    /// 1. `attention == human_needed` (a diagnosed `Health::Error`):
    ///    `read_worker{name}` on the terminal, so the caller sees the
    ///    diagnosed cause -- the record already carries `health_reason`.
    /// 2. `attention == read_inbox` *and* an outbox file is present
    ///    (`crate::inbox::has_outbox`, the same probe behind the
    ///    record's `has_outbox` field): `read_worker{name, inbox:true}`.
    ///    `attention_for` maps every settled `done`/`error` to
    ///    `read_inbox` unconditionally, without probing the file, so a
    ///    done worker with no outbox is not hard evidence there is a
    ///    report to read and gets no suggestion here.
    /// 3. `attention == approve_needed` (`pending` approval): there is
    ///    no MCP approval tool and this field must never pretend there
    ///    is one, so the suggestion is an observation only --
    ///    `list_workers` re-issued with the caller's own
    ///    `objective`/`parent` filters preserved (absent filters stay
    ///    absent, an explicit empty `parent` stays empty/root) -- with
    ///    a reason that says human approval is required outside MCP
    ///    (`mx worker approve NAME` or the dashboard). Tranche: emit
    ///    that re-list rather than nothing, because the pending record
    ///    is already visible and the re-list is how its outcome is
    ///    observed; the reason carries the human-approval fact the
    ///    tool call cannot.
    ///
    /// Policy filter, reusing the `denial_hint` style of
    /// `crate::policy` (consultative, never a refusal): a candidate
    /// whose tool `self.policy.allows` rejects is skipped for the next
    /// candidate, and when none is permitted the field is absent.
    /// Through `call_tool` the gate has already required the tool this
    /// handler serves, so the `list_workers` candidate is permitted by
    /// construction there; the check stays as defence in depth for
    /// direct dispatch. `wait`/`none` records never suggest anything.
    fn list_next_action(
        &self,
        workers: &[registry::Worker],
        objective: Option<&str>,
        parent: Option<&str>,
    ) -> Option<String> {
        if self.policy.allows("read_worker") {
            for worker in workers {
                if worker::attention_for(worker) == worker::Attention::HumanNeeded {
                    return Some(next_action_json(
                        "read_worker",
                        &format!(
                            "{{\"name\":{}}}",
                            registry::json_string(&worker.name)
                        ),
                        &format!(
                            "worker `{}` needs human attention (attention human_needed); read its terminal output to see the diagnosed cause",
                            crate::util::display_safe(&worker.name, false)
                        ),
                    ));
                }
            }
            for worker in workers {
                if worker::attention_for(worker) == worker::Attention::ReadInbox
                    && crate::inbox::has_outbox(worker)
                {
                    return Some(next_action_json(
                        "read_worker",
                        &format!(
                            "{{\"name\":{},\"inbox\":true}}",
                            registry::json_string(&worker.name)
                        ),
                        &format!(
                            "worker `{}` is {} (attention read_inbox) and has an outbox; read its inbox reports",
                            crate::util::display_safe(&worker.name, false),
                            worker.status_label()
                        ),
                    ));
                }
            }
        }
        if self.policy.allows("list_workers") {
            if let Some(worker) = workers
                .iter()
                .find(|w| worker::attention_for(w) == worker::Attention::ApproveNeeded)
            {
                let mut args = String::from("{");
                let mut first = true;
                if let Some(objective) = objective {
                    let _ = write!(args, "\"objective\":{}", registry::json_string(objective));
                    first = false;
                }
                if let Some(parent) = parent {
                    if !first {
                        args.push(',');
                    }
                    let _ = write!(args, "\"parent\":{}", registry::json_string(parent));
                }
                args.push('}');
                let shown = crate::util::display_safe(&worker.name, false);
                return Some(next_action_json(
                    "list_workers",
                    &args,
                    &format!(
                        "worker `{shown}` is pending approval (approve_needed): human approval is required outside MCP (`mx worker approve {shown}` or the dashboard) and there is no MCP approval tool; re-list with the same filters to observe the outcome"
                    ),
                ));
            }
        }
        None
    }

    pub(super) fn list_models(&self, args: Option<&[(String, Value)]>) -> Result<String, String> {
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

    pub(super) fn read_worker(&self, args: Option<&[(String, Value)]>) -> Result<(String, Option<String>), String> {
        let name = string_arg(args, "name")?;
        let mut a = find(&self.root, &name)?;
        // `inbox: true` reads the structured reports a worker
        // appended to its OUTBOX.jsonl instead of its terminal. Only
        // complete new lines come back, and the resolved caller's own
        // cursor advances only after the report has been built for
        // delivery (see `read_channel`), so two parents advance
        // independently and one committed caller is not handed the same
        // report again. Delivery is at-least-once, never exactly-once:
        // a crash between building the reply and committing replays the
        // lines for that caller. A worker with no outbox is an empty
        // read, not an error: it simply never reported.
        let inbox_flag = optional_bool_arg(args, "inbox")?.unwrap_or(false);
        let messages_flag = optional_bool_arg(args, "messages")?.unwrap_or(false);
        if inbox_flag && messages_flag {
            return Err("arguments `inbox` and `messages` are mutually exclusive".to_string());
        }
        // Validate response_format for every branch, even the channel one
        // that ignores cap, so a bad value fails the same way anywhere.
        let format = optional_string_arg(args, "response_format")?.unwrap_or_default();
        let cap = match format.as_str() {
            "" | "detailed" => 80,
            "concise" => 20,
            other => {
                return Err(format!(
                    "argument `response_format` must be concise or detailed (got `{}`)",
                    crate::util::display_safe(other, false)
                ))
            }
        };
        // A channel read reports the record's own status line and never
        // touches the pane, so the tmux probe is pure cost there.
        if inbox_flag || messages_flag {
            return self.read_channel(args, &a, inbox_flag);
        }
        // Refresh before reporting: the registry record alone said
        // "running" for a dead or vanished session, so a client
        // checking isError saw success on a worker that was gone. The
        // tool answer carries no warning field, so the refresh warning
        // is logged where `mx log` can find it.
        let (warning, _) = worker::refresh_statuses(
            &self.root,
            Some(&self.cfg),
            std::slice::from_mut(&mut a),
            false,
        );
        if let Some(warning) = warning {
            crate::log::warning("mcp read_worker", &warning);
        }
        // has_session is true for a dead pane too (remain-on-exit),
        // and capturing that pane returns the harness final output.
        let target = crate::worker::tmux_for(&a);
        let captured = if target.has_session(&a.session) {
            crate::util::sanitize_terminal_text(&target.capture(&a.session, cap)?)
        } else {
            return Err(format!(
                "worker `{}` has no session (status: {})",
                crate::util::display_safe(&a.name, false),
                a.status_label()
            ));
        };
        // `capture` returns up to `cap` history lines plus the visible pane, so
        // trim to the last `cap` lines and report truncation honestly: true iff
        // lines were actually dropped.
        let captured_lines: Vec<&str> = captured.lines().collect();
        let truncated = captured_lines.len() > cap;
        let start = captured_lines.len().saturating_sub(cap);
        let output = captured_lines[start..].join("\n");
        let mut text = worker_text(&a.name, &a.harness, a.status_label(), &a.task, &output);
        if truncated {
            let _ = write!(text, 
                "\n… (truncated to last {cap} lines; older output was dropped)"
            );
        }
        let lines = output
            .lines()
            .map(registry::json_string)
            .collect::<Vec<_>>()
            .join(",");
        let structured = format!(
            "{{\"name\":{},\"harness\":{},\"status\":{},\"task\":{},\"truncated\":{},\"lines\":[{}]}}",
            registry::json_string(&a.name),
            registry::json_string(&a.harness),
            registry::json_string(a.status_label()),
            registry::json_string(&a.task),
            truncated,
            lines
        );
        Ok((text, Some(structured)))
    }

    /// The `next_action` for a channel (`inbox`/`messages`) reply
    /// (A1-2, inbox channel only), calibrated on the fields this
    /// reply really carries -- `name`, `harness`, `status`, `task`,
    /// `channel`, `cursor`, `lines` -- or `None` on a healthy read.
    ///
    /// 1. More complete lines remain after the returned cursor
    ///    (`has_more`, derived -- see `inbox_has_more`): suggest
    ///    `read_worker{name, inbox:true, since:<returned cursor>}`,
    ///    i.e. the same call replayed from that cursor. A plain
    ///    non-empty inbox read is *not* this state: the scan returns
    ///    every complete line to EOF and the stored cursor commits,
    ///    so suggesting `since=<end cursor>` there would only replay
    ///    an empty tail.
    /// 2. Empty inbox for a `done`/`error` worker (no lines returned
    ///    -- no outbox file, or a cursor already at EOF): suggest
    ///    `list_workers{parent:<the record's parent>}` (an empty
    ///    parent stays the explicit root filter `""`) so the caller
    ///    can look for the outcome among the siblings. A still
    ///    `running`/`waiting` worker with an empty inbox is the
    ///    normal in-progress case and gets nothing.
    ///
    /// Calibration note: the real inbox `Outcome` carries no
    /// `has_more`/`truncated` flag and this perimeter forbids
    /// touching `src/inbox`, so rule 1 is derived from the returned
    /// cursor plus the channel file (see the probe). Either rule is
    /// emitted only when `self.policy.allows` accepts the suggested
    /// tool, the same consultation style as `list_next_action`. The
    /// `messages` channel is out of the bounded scope and never
    /// suggests.
    fn read_inbox_next_action(
        &self,
        a: &registry::Worker,
        inbox: bool,
        outcome: &crate::inbox::Outcome,
    ) -> Option<String> {
        if !inbox {
            return None;
        }
        if self.policy.allows("read_worker") {
            if let Some(cursor) = outcome.cursor.as_deref() {
                if inbox_has_more(&outcome.path, cursor) {
                    return Some(next_action_json(
                        "read_worker",
                        &format!(
                            "{{\"name\":{},\"inbox\":true,\"since\":{}}}",
                            registry::json_string(&a.name),
                            registry::json_string(cursor)
                        ),
                        &format!(
                            "inbox for worker `{}` has more complete lines after the returned cursor (has_more); continue with read_worker using `since` set to that cursor",
                            crate::util::display_safe(&a.name, false)
                        ),
                    ));
                }
            }
        }
        if outcome.lines.is_empty()
            && matches!(a.status_label(), "done" | "error")
            && self.policy.allows("list_workers")
        {
            return Some(next_action_json(
                "list_workers",
                &format!(
                    "{{\"parent\":{}}}",
                    registry::json_string(&a.parent)
                ),
                &format!(
                    "inbox for worker `{}` is empty while its status is {} and no report was returned; list the workers under its parent to look for the outcome there",
                    crate::util::display_safe(&a.name, false),
                    a.status_label()
                ),
            ));
        }
        None
    }

    /// The `inbox: true` / `messages: true` branch of `read_worker`: read
    /// one cursor-disciplined channel of the worker and format the report.
    /// The two channels differ only in reader, log tag and path label;
    /// the output strings must stay byte-identical to the old branches.
    /// Delivery is at-least-once, never exactly-once: the pending read is
    /// keyed by the resolved MCP caller and committed only after both
    /// reply strings have been fully built, so a crash before the
    /// commit replays the lines for that caller on its next read.
    pub(super) fn read_channel(
        &self,
        args: Option<&[(String, Value)]>,
        a: &registry::Worker,
        inbox: bool,
    ) -> Result<(String, Option<String>), String> {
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
        // Key the cursor by the resolved MCP caller alone
        // (`self.caller`, record-backed via `effective_worker_name`):
        // two parents reading the same worker advance independently.
        // Never fall back to a forgeable `MX_AGENT` environment read
        // here when a resolved caller exists -- and when none does
        // (orchestrator, pane without a record, no claim) `resolved`
        // maps `None` to the legacy per-worker cursor, as before.
        let reader = crate::inbox::ReaderKey::resolved(
            self.caller.effective_worker_name(&self.root).as_deref(),
        );
        let (mut pending, tag, label) = if inbox {
            (
                crate::inbox::read_pending_for_reader(&self.root, a, &options, &reader)?,
                "mcp inbox",
                "Outbox",
            )
        } else {
            (
                crate::messages::read_pending_for_reader(&self.root, a, &options, &reader)?,
                "mcp messages",
                "Messages",
            )
        };
        for warning in &pending.outcome.warnings {
            crate::log::warning(tag, warning);
        }
        let cursor_json = pending
            .outcome
            .cursor
            .clone()
            .map_or_else(|| "null".to_string(), |c| registry::json_string(&c));
        let channel = if inbox { "inbox" } else { "messages" };
        let mut structured = format!(
            "{{\"name\":{},\"harness\":{},\"status\":{},\"task\":{},\"channel\":{},\"cursor\":{},\"lines\":{}",
            registry::json_string(&a.name),
            registry::json_string(&a.harness),
            registry::json_string(a.status_label()),
            registry::json_string(&a.task),
            registry::json_string(channel),
            cursor_json,
            pending.outcome.lines_json()
        );
        // Additive `next_action` (A1-2, bounded to list/read): the
        // field travels in structuredContent only. The text reply
        // below keeps its pinned terminal format (header, channel
        // path, `Cursor:` line, lines JSON) byte for byte -- growing
        // a line there would change a format existing readers parse,
        // so the structured field is the documented carrier and old
        // clients simply ignore it. Absent on a healthy channel read,
        // leaving `structured` byte-identical then.
        if let Some(next_action) = self.read_inbox_next_action(a, inbox, &pending.outcome) {
            structured.push_str(",\"next_action\":");
            structured.push_str(&next_action);
        }
        structured.push('}');
        let text = format!(
            "{}\n{}: {}\nCursor: {}\n\n{}",
            worker_header(&a.name, &a.harness, a.status_label(), &a.task),
            label,
            crate::util::display_safe(&pending.outcome.path.display().to_string(), false),
            pending
                .outcome
                .cursor
                .clone()
                .unwrap_or_else(|| "null".to_string()),
            pending.outcome.lines_json()
        );
        // Delivery first: both reply strings are fully built above, so
        // only now commit this caller's cursor. A commit failure
        // degrades to a warning (the lines replay next read by this
        // caller) instead of hiding a report that was handed back.
        if let Err(e) = pending.commit() {
            crate::log::warning(
                tag,
                &format!(
                    "cursor not saved: {}",
                    crate::util::display_safe(&e, false)
                ),
            );
        }
        Ok((text, Some(structured)))
    }
}

/// One additive `next_action` object: `{"tool":...,"args":{...},"reason":...}`.
/// `args` arrives already rendered as a JSON object by the caller (each
/// handler builds only the fields its suggestion needs); `tool` and
/// `reason` are escaped here. The shape mirrors the server-formulated
/// redirect of the `denial_hint` family (`src/policy`): the server names
/// the valid next call, the caller never invents it.
fn next_action_json(tool: &str, args: &str, reason: &str) -> String {
    format!(
        "{{\"tool\":{},\"args\":{},\"reason\":{}}}",
        registry::json_string(tool),
        args,
        registry::json_string(reason)
    )
}

/// Whether a complete inbox line remains after `cursor` in the channel
/// file at `path` -- the derived `has_more` of `read_inbox_next_action`.
///
/// The real scan (`src/inbox/read.rs`) returns every complete line it
/// buffers and exposes no `has_more` flag: past the buffered window
/// (the scan cap, or the bounded oversized-line skips) the returned
/// cursor can sit before further complete lines, and an incomplete
/// trailing line being written also sits after it. So: decode the
/// returned cursor, then look for a newline at or after its offset --
/// a newline there terminates at least one more complete line,
/// reaching EOF without one means only an incomplete tail (or
/// nothing) remains. The probe is bounded and conservative: it reads
/// at most 1 MiB past the cursor, a longer unterminated stretch
/// reports no-more rather than risk a false suggestion, and every
/// error (undecodable cursor, vanished file, seek/read failure --
/// including a rotation racing the read) likewise reports no-more.
/// The suggestion it gates is advisory only, so a false negative
/// degrades to today's behaviour (no field) and a false positive at
/// worst to one empty replay.
fn inbox_has_more(path: &std::path::Path, cursor: &str) -> bool {
    use std::io::{Read as _, Seek as _, SeekFrom};
    const PROBE_CAP: u64 = 1 << 20;
    let Ok(end) = crate::inbox::Cursor::decode(cursor) else {
        return false;
    };
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if meta.len() <= end.byte_offset {
        return false;
    }
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    if file.seek(SeekFrom::Start(end.byte_offset)).is_err() {
        return false;
    }
    let mut remaining = PROBE_CAP.min(meta.len() - end.byte_offset);
    let mut chunk = [0u8; 8192];
    while remaining > 0 {
        let want = remaining.min(chunk.len() as u64) as usize;
        let Ok(n) = file.read(&mut chunk[..want]) else {
            return false;
        };
        if n == 0 {
            return false;
        }
        if chunk[..n].contains(&b'\n') {
            return true;
        }
        remaining -= n as u64;
    }
    false
}
