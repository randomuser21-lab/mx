//! `mx worker spawn`, `approve`, `deny` and `spawn-team`: creating workers,
//! one or a whole batch, and launching a pending one recorded by `--approve`.

use super::lifecycle::enter_agent;
use super::policy::{caller_parent, enforce_worker_policy_for};
use crate::config::Config;
use crate::log;
use crate::registry;
use crate::tmux::Tmux;
use crate::util;
use crate::worker::{self, SpawnRequest};
use std::path::{Path, PathBuf};
pub(crate) fn cmd_spawn(
    root: &Path,
    cfg: &Config,
    tmux: &Tmux,
    args: &[String],
) -> Result<i32, String> {
    // A restricted worker drives mx through the CLI as well as through MCP.
    // Refuse the command here so the policy is not just a prompt hint. The
    // caller is resolved once (pane first, SPEC-02) and reused below as the
    // child's parent: the environment alone must not reparent a grandchild
    // to the root when the pane names a restricted caller (ID-01).
    let caller = worker::resolve_caller(root);
    let parent_of_caller = caller_parent(root, &caller);
    enforce_worker_policy_for(root, "spawn", args, &caller, parent_of_caller.as_deref())?;
    let mut name = None;
    let mut harness = None;
    let mut task = None;
    let mut dir = None;
    let mut mx_tools = None;
    let mut objective = String::new();
    let mut model = String::new();
    let mut open = false;
    // `--approve` records the worker and stops; the harness starts only after
    // `mx worker approve NAME`. The config default applies when neither the
    // flag nor its negation is given.
    let mut approve: Option<bool> = None;
    let mut approve_timeout: Option<u64> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--name" | "-n" => {
                name = Some(args.get(i + 1).ok_or("--name needs a value")?.clone());
                i += 2;
            }
            "--harness" | "-H" => {
                harness = Some(args.get(i + 1).ok_or("--harness needs a value")?.clone());
                i += 2;
            }
            "--task" | "-t" => {
                task = Some(args.get(i + 1).ok_or("--task needs a value")?.clone());
                i += 2;
            }
            "--dir" | "-d" => {
                dir = Some(args.get(i + 1).ok_or("--dir needs a value")?.clone());
                i += 2;
            }
            "--mx-tools" => {
                mx_tools = Some(
                    args.get(i + 1)
                        .ok_or("--mx-tools needs `all`, `parent-only`, `none` or a list")?
                        .clone(),
                );
                i += 2;
            }
            "--objective" | "-O" => {
                objective.clone_from(
                    args
                        .get(i + 1)
                        .ok_or("--objective needs a name; see `mx objective list`")?,
                );
                i += 2;
            }
            "--model" | "-m" => {
                model.clone_from(
                    args
                        .get(i + 1)
                        .ok_or("--model needs a model name; see `mx models`")?,
                );
                i += 2;
            }
            "--approve" => {
                approve = Some(true);
                i += 1;
            }
            "--no-approve" => {
                approve = Some(false);
                i += 1;
            }
            "--approve-timeout" => {
                let raw = args.get(i + 1).ok_or("--approve-timeout needs seconds")?;
                approve_timeout = Some(raw.parse::<u64>().map_err(|_| {
                    format!(
                        "invalid --approve-timeout `{}`: use a whole number of seconds",
                        util::display_safe(raw, false)
                    )
                })?);
                i += 2;
            }
            "--open" => {
                open = true;
                i += 1;
            }
            other if other.starts_with('-') => {
                // Name the flags agents ask about by name: half of the
                // preflight in the wild is checking whether they exist.
                if other == "--brief" {
                    return Err(
                        "unknown spawn option `--brief`: not implemented yet; pass the text\n  through --task, or write a file and reference it from the task".to_string(),
                    );
                }
                if other == "--deadline" || other == "--warn-at" || other == "--on-deadline" {
                    return Err(format!(
                        "unknown spawn option `{}`: deadlines are not implemented yet; a\n  worker runs until it finishes or is killed",
                        util::display_safe(other, false)
                    ));
                }
                if other == "--label" {
                    return Err(
                        "unknown spawn option `--label`: not implemented yet; --name is the only\n  identifier, and it is shown verbatim in the dashboard".to_string(),
                    );
                }
                return Err(format!(
                    "unknown spawn option `{}`\n\n  run `mx worker spawn --help` for the options mx accepts",
                    util::display_safe(other, false)
                ));
            }
            other => {
                if task.is_none() {
                    task = Some(other.to_string());
                } else {
                    return Err(format!(
                        "unexpected argument `{}`",
                        util::display_safe(other, false)
                    ));
                }
                i += 1;
            }
        }
    }
    let task = task.unwrap_or_default();
    let name = name.unwrap_or_else(worker::generate_name);
    let harness = harness.unwrap_or_else(|| cfg.general.default_harness.clone());
    let dir = dir.map(PathBuf::from);
    let spawned = worker::spawn(
        root,
        cfg,
        tmux,
        &SpawnRequest {
            name,
            harness,
            task,
            dir,
            resume: false,
            fresh: false,
            created: None,
            orchestrator: None,
            parent: Some(caller.spawn_parent(root)?),
            mx_tools,
            objective,
            model,
            memory_mb: None,
            pending: approve.unwrap_or(cfg.general.default_approve),
            approve_timeout_secs: approve_timeout.unwrap_or(0),
        },
    )?;
    for warning in &spawned.warnings {
        log::warning("spawn", warning);
    }
    // A pending worker has no session yet: printing the session line would
    // name something that does not exist and `open` would fail on it.
    if &*spawned.agent.status == "pending" {
        println!(
            "{}  {}  pending approval",
            util::display_safe(&spawned.agent.name, false),
            util::display_safe(&spawned.agent.harness, false)
        );
        println!(
            "  approve with: mx worker approve {}",
            util::display_safe(&spawned.agent.name, false)
        );
        return Ok(0);
    }
    println!(
        "{}  {}  {}",
        util::display_safe(&spawned.agent.session, false),
        util::display_safe(&spawned.agent.name, false),
        util::display_safe(&spawned.agent.harness, false)
    );
    if open {
        enter_agent(&spawned.agent, cfg, tmux)?;
    }
    Ok(0)
}

/// `mx worker approve NAME`: launch a worker recorded by `spawn --approve`.
pub(crate) fn cmd_approve(
    root: &Path,
    cfg: &Config,
    tmux: &Tmux,
    args: &[String],
) -> Result<i32, String> {
    let mut name = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--name" | "-n" => {
                name = Some(args.get(i + 1).ok_or("--name needs a value")?.clone());
                i += 2;
            }
            other if other.starts_with('-') => {
                return Err(format!(
                    "unknown approve option `{}`\n\n  usage: mx worker approve NAME",
                    util::display_safe(other, false)
                ));
            }
            other => {
                if name.is_some() {
                    return Err(format!(
                        "unexpected argument `{}`",
                        util::display_safe(other, false)
                    ));
                }
                name = Some(other.to_string());
                i += 1;
            }
        }
    }
    let name = name.ok_or("approve needs a worker name")?;
    let spawned = worker::approve(root, cfg, tmux, &name)?;
    for warning in &spawned.warnings {
        log::warning("approve", warning);
    }
    println!(
        "{}  {}  {}",
        util::display_safe(&spawned.agent.session, false),
        util::display_safe(&spawned.agent.name, false),
        util::display_safe(&spawned.agent.harness, false)
    );
    Ok(0)
}

/// `mx worker deny NAME [REASON]`: refuse a pending worker. The record stays
/// as `denied` so the request and its reason remain auditable.
pub(crate) fn cmd_deny(root: &Path, args: &[String]) -> Result<i32, String> {
    let mut name = None;
    let mut reason = String::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--name" | "-n" => {
                name = Some(args.get(i + 1).ok_or("--name needs a value")?.clone());
                i += 2;
            }
            "--reason" => {
                reason.clone_from(args.get(i + 1).ok_or("--reason needs text")?);
                i += 2;
            }
            other if other.starts_with('-') => {
                return Err(format!(
                    "unknown deny option `{}`\n\n  usage: mx worker deny NAME [REASON]",
                    util::display_safe(other, false)
                ));
            }
            other => {
                if name.is_none() {
                    name = Some(other.to_string());
                } else if reason.is_empty() {
                    reason = other.to_string();
                } else {
                    return Err(format!(
                        "unexpected argument `{}`",
                        util::display_safe(other, false)
                    ));
                }
                i += 1;
            }
        }
    }
    let name = name.ok_or("deny needs a worker name")?;
    let worker = worker::deny(root, &name, &reason)?;
    println!(
        "{}  denied{}",
        util::display_safe(&worker.name, false),
        if reason.trim().is_empty() {
            String::new()
        } else {
            format!("  ({})", util::display_safe(reason.trim(), false))
        }
    );
    Ok(0)
}
/// Start several workers from one JSON specification.
///
/// The file is the same shape the MCP `spawn_team` tool takes, so a spec a
/// harness writes can be replayed by hand, and a spec debugged by hand can be
/// handed to a harness unchanged.
pub(crate) fn cmd_spawn_team(
    root: &Path,
    cfg: &Config,
    tmux: &Tmux,
    args: &[String],
) -> Result<i32, String> {
    // Same resolved caller as a single spawn (ID-02): team members are
    // parented to the caller, never to whatever `MX_PARENT` claims.
    let caller = worker::resolve_caller(root);
    let parent_of_caller = caller_parent(root, &caller);
    enforce_worker_policy_for(root, "spawn-team", args, &caller, parent_of_caller.as_deref())?;
    let mut file = None;
    let mut open = false;
    // Streaming overrides: each is optional, and an absent one leaves the
    // spec's own value (or no budget at all) in place.
    let mut max_in_flight: Option<usize> = None;
    let mut memory_budget: Option<u64> = None;
    let mut settle_secs: Option<u64> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--open" => {
                open = true;
                i += 1;
            }
            // `--max-in-flight N` and `--memory-budget MB` are the two knobs
            // the wave script had and mx lacked: at most N members at once,
            // and only while their declared memory fits in MB.
            "--max-in-flight" => {
                let raw = args
                    .get(i + 1)
                    .ok_or("--max-in-flight needs a number of members")?;
                max_in_flight = Some(raw.parse::<usize>().map_err(|_| {
                    format!(
                        "invalid --max-in-flight `{}`: use a whole number of members",
                        util::display_safe(raw, false)
                    )
                })?);
                i += 2;
            }
            "--memory-budget" => {
                let raw = args
                    .get(i + 1)
                    .ok_or("--memory-budget needs a number of megabytes")?;
                memory_budget = Some(raw.parse::<u64>().map_err(|_| {
                    format!(
                        "invalid --memory-budget `{}`: use a whole number of megabytes",
                        util::display_safe(raw, false)
                    )
                })?);
                i += 2;
            }
            "--stream-timeout" => {
                let raw = args
                    .get(i + 1)
                    .ok_or("--stream-timeout needs a number of seconds")?;
                settle_secs = Some(raw.parse::<u64>().map_err(|_| {
                    format!(
                        "invalid --stream-timeout `{}`: use a whole number of seconds",
                        util::display_safe(raw, false)
                    )
                })?);
                i += 2;
            }
            "--file" | "-f" => {
                file = Some(
                    args.get(i + 1)
                        .ok_or("--file needs a path to a JSON team spec")?
                        .clone(),
                );
                i += 2;
            }
            other if other.starts_with('-') => {
                return Err(format!(
                    "unknown spawn-team option `{}`\n\n  usage: mx worker spawn-team --file SPEC.json [--open] [--max-in-flight N] [--memory-budget MB] [--stream-timeout SECS]\n  run `mx worker spawn-team --help` for the spec shape",
                    util::display_safe(other, false)
                ))
            }
            other => {
                if file.is_some() {
                    return Err("mx worker spawn-team takes one spec file".to_string());
                }
                file = Some(other.to_string());
                i += 1;
            }
        }
    }
    let path = file.ok_or(
        "mx worker spawn-team needs a spec file: mx worker spawn-team --file team.json\n\n  run `mx worker spawn-team --help` for the spec shape",
    )?;
    // The path is read raw, but every message that carries it is display text.
    let text = std::fs::read_to_string(&path).map_err(|e| {
        format!(
            "cannot read {}: {}",
            util::display_safe(&path, false),
            util::display_safe(&e.to_string(), false)
        )
    })?;
    let spec = registry::Json::parse(&text).map_err(|e| {
        format!(
            "{}: {}",
            util::display_safe(&path, false),
            util::display_safe(&e, false)
        )
    })?;
    let spec = worker::team_spec_from_json(&spec).map_err(|e| {
        format!(
            "{}: {}",
            util::display_safe(&path, false),
            util::display_safe(&e, false)
        )
    })?;
    // The members' parent is the resolved caller's spawn parent (`""` is an
    // explicit root), decided once above - never `MX_PARENT` from the
    // caller's environment, which named the grandparent and rooted the
    // members under it (ID-02).
    let parent = caller.spawn_parent(root)?;
    // A flag beats the spec, and a spec that names no budget at all keeps the
    // old behaviour: every member starts at once. The budget is copied out
    // before `requests` consumes the spec.
    let spec_budget = spec.budget;
    let budget = worker::StreamBudget {
        max_in_flight: max_in_flight.or(spec_budget.max_in_flight),
        memory_mb: memory_budget.or(spec_budget.memory_mb),
        settle_secs: settle_secs.unwrap_or(spec_budget.settle_secs),
    };
    let requests = spec.requests(Some(parent.as_str()), &cfg.general.default_harness);
    let team = worker::spawn_team(root, cfg, tmux, requests, budget)?;
    println!("{}", team.to_json());
    for spawned in &team.created {
        for warning in &spawned.warnings {
            log::warning(
                &format!(
                    "spawn-team {}",
                    util::display_safe(&spawned.agent.name, false)
                ),
                warning,
            );
        }
    }
    if open {
        if let Some(first) = team.created.first() {
            enter_agent(&first.agent, cfg, tmux)?;
        }
    }
    // A deferred member is a partial team, not a success: the caller asked for
    // a whole batch and the budget stopped it early. The report says which
    // ones never started, and this says why on stderr as well.
    if !team.deferred.is_empty() {
        log::warning(
            "spawn-team",
            &format!(
                "streaming stopped before {} of {} members started (settle timeout): {}",
                team.deferred.len(),
                team.created.len() + team.failed.len() + team.deferred.len(),
                team.deferred.join(", ")
            ),
        );
    }
    // A batch where nothing started, one the budget stopped early, or one with
    // a member that failed after pre-flight is a failure even though the report
    // was produced: an orchestrator parsing the exit code must not read a
    // partial team as success.
    if team.created.is_empty() || !team.deferred.is_empty() || !team.failed.is_empty() {
        return Ok(1);
    }
    Ok(0)
}
