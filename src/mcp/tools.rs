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
        // daemon session was still working.
        let _ = worker::refresh_statuses(&self.root, Some(&self.cfg), &mut workers, false);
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
        out.push_str("]}");
        Ok(out)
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
        let structured = format!(
            "{{\"name\":{},\"harness\":{},\"status\":{},\"task\":{},\"channel\":{},\"cursor\":{},\"lines\":{}}}",
            registry::json_string(&a.name),
            registry::json_string(&a.harness),
            registry::json_string(a.status_label()),
            registry::json_string(&a.task),
            registry::json_string(channel),
            cursor_json,
            pending.outcome.lines_json()
        );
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
