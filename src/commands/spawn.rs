//! `mx worker spawn`, `approve`, `deny` and `spawn-team`: creating workers,
//! one or a whole batch, and launching a pending one recorded by `--approve`.

use super::lifecycle::enter_agent;
use super::{unknown_option, ArgCursor};
use crate::config::Config;
use crate::log;
use crate::registry;
use crate::tmux::Tmux;
use crate::util;
use crate::worker::{self, SpawnRequest};
use std::path::{Path, PathBuf};

struct SpawnArgs {
    name: Option<String>,
    harness: Option<String>,
    task: Option<String>,
    dir: Option<String>,
    objective: String,
    model: String,
    open: bool,
    /// `--approve` records the worker and stops; the harness starts only after
    /// `mx worker approve NAME`. The config default applies when neither the
    /// flag nor its negation is given.
    approve: Option<bool>,
    approve_timeout: Option<u64>,
}

fn parse_spawn_args(args: &[String]) -> Result<SpawnArgs, String> {
    let mut name = None;
    let mut harness = None;
    let mut task = None;
    let mut dir = None;
    let mut objective = String::new();
    let mut model = String::new();
    let mut open = false;
    let mut approve: Option<bool> = None;
    let mut approve_timeout: Option<u64> = None;
    let mut cursor = ArgCursor::new(args);
    while let Some(arg) = cursor.next() {
        match arg {
            "--name" | "-n" => {
                name = Some(cursor.flag_value("--name needs a value")?.clone());
            }
            "--harness" | "-H" => {
                harness = Some(cursor.flag_value("--harness needs a value")?.clone());
            }
            "--task" | "-t" => {
                task = Some(cursor.flag_value("--task needs a value")?.clone());
            }
            "--dir" | "-d" => {
                dir = Some(cursor.flag_value("--dir needs a value")?.clone());
            }
            "--objective" | "-O" => {
                objective.clone_from(
                    cursor.flag_value("--objective needs a name; see `mx objective list`")?,
                );
            }
            "--model" | "-m" => {
                model.clone_from(cursor.flag_value("--model needs a model name; see `mx models`")?);
            }
            "--approve" => {
                approve = Some(true);
            }
            "--no-approve" => {
                approve = Some(false);
            }
            "--approve-timeout" => {
                let raw = cursor.flag_value("--approve-timeout needs seconds")?;
                approve_timeout = Some(raw.parse::<u64>().map_err(|_| {
                    format!(
                        "invalid --approve-timeout `{}`: use a whole number of seconds",
                        util::display_safe(raw, false)
                    )
                })?);
            }
            "--open" => {
                open = true;
            }
            other if ArgCursor::looks_like_option(other) => {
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
                return Err(unknown_option(
                    "spawn",
                    other,
                    "run `mx worker spawn --help` for the options mx accepts",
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
            }
        }
    }
    Ok(SpawnArgs {
        name,
        harness,
        task,
        dir,
        objective,
        model,
        open,
        approve,
        approve_timeout,
    })
}

pub(crate) fn cmd_spawn(
    root: &Path,
    cfg: &Config,
    tmux: &Tmux,
    args: &[String],
) -> Result<i32, String> {
    // The caller is resolved once (pane first, SPEC-02) and reused below as
    // the child's parent: the environment alone must not reparent a
    // grandchild to the root (ID-01).
    let caller = worker::resolve_caller(root);
    let SpawnArgs {
        name,
        harness,
        task,
        dir,
        objective,
        model,
        open,
        approve,
        approve_timeout,
    } = parse_spawn_args(args)?;
    let task = task.unwrap_or_default();
    let name = name.unwrap_or_else(worker::generate_name);
    let harness = harness.unwrap_or_else(|| cfg.general.default_harness.clone());
    let dir = dir.map(PathBuf::from);
    let pending = approve.unwrap_or(cfg.general.default_approve);
    // A deadline only means anything while a request is pending, so without
    // one the flag used to be parsed, stored and never read again: a caller
    // that asked for an expiry got a worker that can never expire. Refuse the
    // contradiction instead of dropping it.
    if approve_timeout.is_some() && !pending {
        return Err(
            "--approve-timeout only applies to a spawn that waits for approval: pass --approve (or set general.default_approve = true)"
                .to_string(),
        );
    }
    // An explicit `0` means "never expire", which is what the config page
    // documents for general.approve_timeout_secs; leaving the flag out keeps
    // meaning "use the config value", so the two are not the same request.
    let approve_timeout_secs = match approve_timeout {
        Some(0) => u64::MAX,
        Some(secs) => secs,
        None => 0,
    };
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
            incarnation: None,
            orchestrator: None,
            parent: Some(caller.spawn_parent(root)?),
            objective,
            model,
            memory_mb: None,
            pending,
            approve_timeout_secs,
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
    // The worker exists but has nothing to do: the reason and the way to
    // resend the task were just printed with the warnings.
    Ok(i32::from(spawned.undelivered.is_some()))
}

/// `mx worker approve NAME`: launch a worker recorded by `spawn --approve`.
pub(crate) fn cmd_approve(
    root: &Path,
    cfg: &Config,
    tmux: &Tmux,
    args: &[String],
) -> Result<i32, String> {
    let mut name = None;
    let mut cursor = ArgCursor::new(args);
    while let Some(arg) = cursor.next() {
        match arg {
            "--name" | "-n" => {
                name = Some(cursor.flag_value("--name needs a value")?.clone());
            }
            other if ArgCursor::looks_like_option(other) => {
                return Err(unknown_option(
                    "approve",
                    other,
                    "usage: mx worker approve NAME",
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
    Ok(i32::from(spawned.undelivered.is_some()))
}

/// `mx worker deny NAME [REASON]`: refuse a pending worker. The record stays
/// as `denied` so the request and its reason remain auditable.
pub(crate) fn cmd_deny(root: &Path, args: &[String]) -> Result<i32, String> {
    let mut name = None;
    let mut reason = String::new();
    let mut cursor = ArgCursor::new(args);
    while let Some(arg) = cursor.next() {
        match arg {
            "--name" | "-n" => {
                name = Some(cursor.flag_value("--name needs a value")?.clone());
            }
            "--reason" => {
                reason.clone_from(cursor.flag_value("--reason needs text")?);
            }
            other if ArgCursor::looks_like_option(other) => {
                return Err(unknown_option(
                    "deny",
                    other,
                    "usage: mx worker deny NAME [REASON]",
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
/// The value of a `spawn-team` streaming flag. Zero is refused: in a spec file
/// it means "not set", and leaving the flag out already says that.
fn stream_limit(raw: &str, flag: &str, unit: &str) -> Result<u64, String> {
    raw.parse::<u64>().ok().filter(|n| *n > 0).ok_or_else(|| {
        format!(
            "invalid {flag} `{}`: use a whole number of {unit}, 1 or more, or leave {flag} out",
            util::display_safe(raw, false)
        )
    })
}

struct TeamArgs {
    path: String,
    open: bool,
    // Streaming overrides: each is optional, and an absent one leaves the
    // spec's own value (or no budget at all) in place.
    max_in_flight: Option<usize>,
    memory_budget: Option<u64>,
    settle_secs: Option<u64>,
    close_done: bool,
    /// Approval gate: absent leaves `general.default_approve` in charge.
    approve: Option<bool>,
}

fn parse_team_args(args: &[String]) -> Result<TeamArgs, String> {
    let mut file = None;
    let mut open = false;
    let mut max_in_flight: Option<usize> = None;
    let mut memory_budget: Option<u64> = None;
    let mut settle_secs: Option<u64> = None;
    let mut close_done = false;
    let mut approve: Option<bool> = None;
    let mut cursor = ArgCursor::new(args);
    while let Some(arg) = cursor.next() {
        match arg {
            "--open" => {
                open = true;
            }
            "--approve" => approve = Some(true),
            "--no-approve" => approve = Some(false),
            "--close-done" => close_done = true,
            "--max-in-flight" => {
                let raw = cursor.flag_value("--max-in-flight needs a number of members")?;
                let members = stream_limit(raw, "--max-in-flight", "members")?;
                max_in_flight = Some(usize::try_from(members).unwrap_or(usize::MAX));
            }
            "--memory-budget" => {
                let raw = cursor.flag_value("--memory-budget needs a number of megabytes")?;
                memory_budget = Some(stream_limit(raw, "--memory-budget", "megabytes")?);
            }
            "--stream-timeout" => {
                let raw = cursor.flag_value("--stream-timeout needs a number of seconds")?;
                settle_secs = Some(stream_limit(raw, "--stream-timeout", "seconds")?);
            }
            "--file" | "-f" => {
                file = Some(
                    cursor
                        .flag_value("--file needs a path to a JSON team spec")?
                        .clone(),
                );
            }
            other if ArgCursor::looks_like_option(other) => {
                return Err(unknown_option(
                    "spawn-team",
                    other,
                    "usage: mx worker spawn-team --file SPEC.json [--open] [--approve|--no-approve] [--max-in-flight N] [--memory-budget MB] [--stream-timeout SECS] [--close-done]\n  run `mx worker spawn-team --help` for the spec shape",
                ))
            }
            other => {
                if file.is_some() {
                    return Err("mx worker spawn-team takes one spec file".to_string());
                }
                file = Some(other.to_string());
            }
        }
    }
    let path = file.ok_or(
        "mx worker spawn-team needs a spec file: mx worker spawn-team --file team.json\n\n  run `mx worker spawn-team --help` for the spec shape",
    )?;
    Ok(TeamArgs {
        path,
        open,
        max_in_flight,
        memory_budget,
        settle_secs,
        close_done,
        approve,
    })
}

fn read_team_spec(path: &str) -> Result<worker::TeamSpec, String> {
    // The path is read raw, but every message that carries it is display text.
    let text = std::fs::read_to_string(path).map_err(|e| {
        format!(
            "cannot read {}: {}",
            util::display_safe(path, false),
            util::display_safe(&e.to_string(), false)
        )
    })?;
    let spec = registry::Json::parse(&text).map_err(|e| {
        format!(
            "{}: {}",
            util::display_safe(path, false),
            util::display_safe(&e, false)
        )
    })?;
    worker::team_spec_from_json(&spec).map_err(|e| {
        format!(
            "{}: {}",
            util::display_safe(path, false),
            util::display_safe(&e, false)
        )
    })
}

/// Start several workers from one JSON specification.
///
/// The spec is a plain JSON object, so a spec a harness writes can be replayed
/// by hand, and a spec debugged by hand can be handed to a harness unchanged.
pub(crate) fn cmd_spawn_team(
    root: &Path,
    cfg: &Config,
    tmux: &Tmux,
    args: &[String],
) -> Result<i32, String> {
    // Same resolved caller as a single spawn (ID-02): team members are
    // parented to the caller, never to whatever `MX_PARENT` claims.
    let caller = worker::resolve_caller(root);
    let TeamArgs {
        path,
        open,
        max_in_flight,
        memory_budget,
        settle_secs,
        close_done,
        approve,
    } = parse_team_args(args)?;
    let spec = read_team_spec(&path)?;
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
        close_done: close_done || spec_budget.close_done,
    };
    if budget.close_done && budget.max_in_flight.is_none() && budget.memory_mb.is_none() {
        return Err(
            "--close-done makes room for the members that wait for their turn: use it with --max-in-flight or --memory-budget"
                .to_string(),
        );
    }
    let mut requests = spec.requests(Some(parent.as_str()), &cfg.general.default_harness);
    // Parity with single `spawn`: `TeamSpec::requests` leaves `pending` at
    // its default (`false`), so apply `--approve`/`--no-approve`, or
    // general.default_approve when neither is given.
    let pending = approve.unwrap_or(cfg.general.default_approve);
    for request in &mut requests {
        request.pending = pending;
    }
    // Same streaming caveat as a started team: pending records hold no
    // in-flight slot and never settle, so keep none of the budget when
    // every member is only being recorded for approval.
    let budget = if pending {
        worker::StreamBudget::default()
    } else {
        budget
    };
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
        // Only a started member has a session to enter. Under
        // general.default_approve every member is pending, and the old
        // unconditional attach failed on a session that does not exist yet,
        // suggesting `restart` — which `restart` itself refuses for a pending
        // worker. Say what happened instead of failing the whole batch.
        match team.created.iter().find(|s| &*s.agent.status != "pending") {
            Some(first) => {
                enter_agent(&first.agent, cfg, tmux)?;
            }
            None if !team.created.is_empty() => {
                log::warning(
                    "spawn-team",
                    "no session to open: every member is pending approval; attach after `mx worker approve NAME`",
                );
            }
            None => {}
        }
    }
    // A deferred member is a partial team, not a success: the caller asked for
    // a whole batch and the budget stopped it early. The report says which
    // ones never started, and this says why on stderr as well.
    if !team.deferred.is_empty() {
        log::warning(
            "spawn-team",
            &format!(
                "streaming stopped before {} of {} members started: {}; not started: {}",
                team.deferred.len(),
                team.created.len() + team.failed.len() + team.deferred.len(),
                team.stopped.as_deref().unwrap_or("stopped"),
                team.deferred.join(", ")
            ),
        );
    }
    // A batch where nothing started, one the budget stopped early, or one with
    // a member that failed after pre-flight or never got its task is a failure
    // even though the report was produced: an orchestrator parsing the exit
    // code must not read a partial team as success.
    if team.created.is_empty()
        || !team.deferred.is_empty()
        || !team.failed.is_empty()
        || team.created.iter().any(|s| s.undelivered.is_some())
    {
        return Ok(1);
    }
    Ok(0)
}
