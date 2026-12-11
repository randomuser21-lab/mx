use super::{unknown_worker_error, inherited_tools, policy_for_record, tmux_for, spawn, SpawnRequest, is_terminal_status, combined_error, check_name, session_slug, session_name, resolve_working_dir, resolve_harness, resolve_lineage, resolve_tools, resolve_objective, build_brief, build_envs, check_spawn_collisions};
use crate::config::{Config, Vars};
use crate::registry::{can_transition, TransitionVia, Worker};
use crate::tmux::Tmux;
use crate::util::display_safe;
use std::path::Path;

/// What a restart may replace. `None`/`false` keeps the recorded value.
pub(crate) struct RestartOptions {
    pub fresh: bool,
    pub mx_tools: Option<String>,
    pub model: Option<String>,
}

pub(crate) fn restart(root: &Path, cfg: &Config, name: &str, fresh: bool) -> Result<Worker, String> {
    let options = RestartOptions {
        fresh,
        mx_tools: None,
        model: None,
    };
    restart_with(root, cfg, name, options)
}

/// Restart a worker with the requested replacements. An omitted option keeps
/// the recorded value.
///
/// Everything that can be prepared without stopping the harness is
/// prepared first (LC-03): MCP wiring, the driver's spawn plan, the
/// modeled launch command, name/session collisions, and the
/// dir/harness/model/lineage/policy validation `spawn` will run. A
/// failure there leaves the live harness running and its record
/// untouched. Once the old session has been stopped, a relaunch
/// failure — tmux refusing the new session, the record changing under
/// the restart — cannot resurrect the old harness; the error says the
/// previous session had already been stopped, and the previous record
/// is restored when its slot is still free. That residual failure is
/// reported, never silent.
pub(crate) fn restart_with(
    root: &Path,
    cfg: &Config,
    name: &str,
    options: RestartOptions,
) -> Result<Worker, String> {
    let RestartOptions {
        fresh,
        mx_tools,
        model,
    } = options;
    let lock = crate::registry::lock(root)?;
    let original = crate::registry::find(root, name)?.ok_or_else(|| unknown_worker_error(name))?;
    // SPEC-01 Restart column, judged BEFORE any session is killed (LC-02):
    // a `pending` worker leaves only by approve/deny/sweep, a `denied` or
    // `killed` worker by nothing - respawning either here would resurrect
    // a refusal or a closed session. Settled `done`/`error`/`paused`
    // workers remain restartable: that revival is the legitimate one.
    if !can_transition(&original.status, "running", TransitionVia::Restart) {
        let legal_exit = match &*original.status {
            "pending" => {
                "approve, deny or let the approval sweep expire it, then start it from there"
            }
            "denied" => "a denied request cannot be restarted",
            "killed" => "a killed worker cannot be restarted; spawn a new one under a free name",
            _ => "only a running/waiting/done/error/paused/exited worker can be restarted",
        };
        return Err(format!(
            "worker `{}` is `{}`; it cannot be restarted: {}",
            display_safe(&original.name, false),
            display_safe(&original.status, false),
            legal_exit
        ));
    }
    let mut candidate = original.clone();
    if let Some(spec) = mx_tools {
        let policy = crate::policy::ToolPolicy::parse(&spec)?;
        candidate.mx_tools = if policy.is_unrestricted() {
            None
        } else {
            Some(policy.names().iter().map(std::string::ToString::to_string).collect())
        };
    }
    // Validate everything that can fail before stopping a live harness. A
    // failed restart must leave the worker running and its record untouched.
    if !candidate.dir.is_dir() {
        return Err(format!(
            "working directory no longer exists: {}",
            display_safe(&candidate.dir.display().to_string(), false)
        ));
    }
    if cfg.harness(&candidate.harness).is_none() {
        return Err(format!(
            "harness `{}` is no longer configured; add it to {}",
            display_safe(&candidate.harness, false),
            display_safe(
                &crate::util::project_config_path(root).display().to_string(),
                false
            )
        ));
    }
    if let Some(model) = model {
        let harness = cfg
            .harness(&candidate.harness)
            .expect("harness checked above");
        if harness.model_args.is_empty() {
            return Err(format!(
                "harness `{}` has no model_args; it cannot take --model",
                display_safe(&candidate.harness, false)
            ));
        }
        candidate.model = model.trim().into();
    }
    let inherited = inherited_tools(root, &candidate.parent)?;
    let requested = policy_for_record(&candidate);
    if !requested.is_subset_of(&inherited) {
        return Err(format!(
            "tool policy `{}` widens what this worker's parent allows (allowed: {})",
            display_safe(&requested.spec(), false),
            display_safe(&inherited.describe(), false)
        ));
    }
    let target = tmux_for(&candidate);
    // LC-03 preflight: prepare everything that can fail without
    // stopping the harness. It runs without the flock — the MCP writes
    // must not queue registry writers behind them, the same rule
    // `spawn` follows for its wiring — so the record is re-read under
    // the lock afterwards and must still be identical to `original`
    // before anything is stopped. A record changed during preflight
    // aborts the restart with the harness untouched.
    drop(lock);
    preflight_restart_launch(root, cfg, &target, &candidate, fresh)?;
    let lock = crate::registry::lock(root)?;
    let unchanged = crate::registry::find(root, name)?.is_some_and(|current| {
        crate::registry::to_json(&current) == crate::registry::to_json(&original)
    });
    if !unchanged {
        return Err(format!(
            "worker `{}` changed while its restart was being prepared; left it and its harness alone",
            display_safe(name, false)
        ));
    }
    match target.session_state(&candidate.session) {
        Ok(true) => target.kill_session(&candidate.session)?,
        Ok(false) => {}
        Err(e) => {
            return Err(format!(
                "cannot check tmux session `{}`: {}",
                display_safe(&candidate.session, false),
                display_safe(&e, false)
            ))
        }
    }
    // Do not hold the flock through respawn's Prime discovery. The expected
    // record comparison makes the gap safe against a concurrent spawn.
    drop(lock);
    // A restart is a NEW incarnation: `respawn_record` mints a fresh token
    // for it (only a restore/reattachment preserves the old one).
    let result =
        respawn_record(root, cfg, &target, &candidate, true, fresh, Some(&original), false);
    match result {
        Ok(worker) => Ok(worker),
        Err(e) => {
            // No second restore attempt here: `respawn_record` owns
            // restoring the previous record into its free slot, and a
            // blind belt here could resurrect a record a concurrent
            // forget removed on purpose. What this layer must add is
            // the truth about the harness: the old session was already
            // stopped before the relaunch failed, so no failure below
            // can be read as "the old worker is still running" (LC-03).
            Err(format!(
                "{e}; the previous tmux session had already been stopped before the relaunch failed, so the old harness is not running"
            ))
        }
    }
}
/// Prepare — and discard — everything `spawn` will need to relaunch
/// `candidate`, without stopping its harness (LC-03).
///
/// This mirrors the request `respawn_record` builds for the relaunch
/// and then runs, in `spawn`'s own order, every step that can fail
/// before `tmux new-session`: name/session validity and collisions
/// (against every record but this incarnation, which the relaunch
/// removes first), an untracked session already occupying the new
/// name, working-directory and harness/model resolution, lineage and
/// depth, the tool-policy subset check, MCP wiring, the driver's
/// spawn plan, and the modeled launch command and environment. The
/// writes MCP wiring and spawn plans make are the same idempotent
/// files the relaunch itself writes, so preparing them early changes
/// nothing the still-running harness reads. What preflight cannot
/// prove is the relaunch itself — tmux accepting the new session —
/// which is why a failure after the kill is reported as such by
/// `restart_with` instead of claiming the old harness survived.
fn preflight_restart_launch(
    root: &Path,
    cfg: &Config,
    tmux: &Tmux,
    candidate: &Worker,
    fresh: bool,
) -> Result<(), String> {
    let name = candidate.name.trim();
    check_name(name)?;
    let slug = session_slug(name, 36);
    let session = session_name(cfg, &slug);
    if !session
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
    {
        return Err(format!(
            "invalid session name `{session}`: use only letters, digits, - and _"
        ));
    }
    // Collisions are judged against every other record: this
    // incarnation still occupies the name and (usually) the session
    // until the relaunch removes it, exactly as `spawn` sees the
    // registry after that removal.
    let existing = crate::registry::list(root)?;
    let others: Vec<Worker> = existing
        .iter()
        .filter(|a| !(a.name == candidate.name && a.same_incarnation(candidate)))
        .cloned()
        .collect();
    check_spawn_collisions(&others, name, &session)?;
    if session != candidate.session.as_ref() && tmux.has_session(&session) {
        return Err(format!(
            "tmux session `{}` already exists but is not tracked; close it or choose another name",
            display_safe(&session, false)
        ));
    }
    let dir = resolve_working_dir(&candidate.dir)?;
    let harness = resolve_harness(cfg, &candidate.harness, &candidate.model)?;
    let kind = crate::harness::from_name(&harness.name);
    // The exact request `respawn_record` will hand to `spawn`: a
    // resumed conversation already contains the original task, except
    // for a fresh restart or a harness that retypes it on resume.
    let request = SpawnRequest {
        name: candidate.name.to_string(),
        harness: harness.name.clone(),
        task: if !fresh
            && !kind.retypes_task_on_resume()
            && (kind.is_omp() || !harness.resume_args.is_empty())
        {
            String::new()
        } else {
            candidate.task.to_string()
        },
        dir: Some(candidate.dir.to_path_buf()),
        resume: true,
        fresh,
        created: Some(candidate.created),
        // Mirrors `respawn_record` for a restart: a new incarnation.
        incarnation: None,
        orchestrator: Some(candidate.orchestrator.to_string()),
        parent: Some(candidate.parent.to_string()),
        mx_tools: Some(match candidate.mx_tools.as_ref() {
            Some(names) => crate::policy::ToolPolicy::from_names(names.iter().cloned()).spec(),
            None => "all".to_string(),
        }),
        objective: candidate.objective.to_string(),
        model: candidate.model.to_string(),
        memory_mb: None,
        pending: false,
        approve_timeout_secs: 0,
    };
    let task = request.task.trim().to_string();
    let (orchestrator, parent, depth) = resolve_lineage(cfg, tmux, &request, name, &others)?;
    let mx_tools = resolve_tools(root, request.mx_tools.as_deref(), &parent)?;
    let (objective_slug, objective_doc) = resolve_objective(root, &request.objective);
    let brief_text = build_brief(
        cfg,
        name,
        &task,
        &dir,
        &session,
        &orchestrator,
        &parent,
        root,
        &objective_slug,
        &objective_doc,
        &mx_tools,
    );
    let mcp = crate::mcpconfig::setup_in(
        root,
        &harness.name,
        name,
        &parent,
        &dir,
        &tmux.socket,
        &mx_tools,
    )?;
    let plan = kind.driver.spawn_plan(&crate::harness::HarnessCtx {
        worker: name,
        parent: &parent,
        root,
        dir: &dir,
        socket: &tmux.socket,
        policy: &mx_tools,
        session: &session,
        resume: true,
        fresh,
    })?;
    let command_args = [mcp.args, plan.args].concat();
    let vars = Vars {
        name,
        task: &task,
        dir: dir.to_str().unwrap_or(""),
        session: &session,
        orchestrator: &orchestrator,
        parent: &parent,
        root: root.to_str().unwrap_or(""),
        brief: &brief_text,
        model: &request.model,
        mcp_args: &command_args,
        home: &crate::util::home_dir()
            .map_or_default(|h| h.display().to_string()),
        uid: &crate::util::uid().to_string(),
        runtime: &crate::util::runtime_dir(),
        objective: &objective_slug,
        objective_text: &objective_doc,
    };
    // Modeled for the same reason the plan is: building the command
    // must happen here, while a failure still leaves the harness up.
    let resume_command = !fresh && !harness.resume_args.is_empty();
    let _command = if resume_command {
        harness.build_resume_command(&vars)
    } else {
        harness.build_command(&vars)
    };
    let _envs = build_envs(
        name,
        &session,
        &orchestrator,
        root,
        &parent,
        depth,
        &brief_text,
        &tmux.socket,
        &mx_tools,
    );
    Ok(())
}

/// Recreate a worker from its saved record, without touching a live session.
/// Used by restart and by restore after a reboot.
///
/// `preserve_incarnation` splits the two callers: a restart passes `false`
/// (the relaunch is a new incarnation and mints a new token, so snapshots
/// of the stopped harness can never be mistaken for it), while restore
/// after a reboot passes `true` (the same worker reattaches, token and
/// all). A legacy `old` with no token to preserve gets a minted one either
/// way, via `build_record`.
#[expect(clippy::too_many_arguments, reason = "the relaunch contract (record, resume/fresh, expected, preserve) is positional at both callers; a struct would only move the names")]
pub(crate) fn respawn_record(
    root: &Path,
    cfg: &Config,
    tmux: &Tmux,
    old: &Worker,
    resume: bool,
    fresh: bool,
    expected: Option<&Worker>,
    preserve_incarnation: bool,
) -> Result<Worker, String> {
    // Hold the lock for the expected-record check and the removal. `spawn`
    // re-checks duplicates itself, so the lock can be released before its
    // Prime discovery rather than blocking every writer for up to ten seconds.
    let lock = crate::registry::lock(root)?;
    // Restore passes the snapshot it listed. If another process changed or
    // forgot the record in the meantime, do not resurrect the stale copy.
    // Compare the full record: `updated` has one-second granularity, so a
    // concurrent forget+spawn in the same second could otherwise look equal.
    if let Some(expected) = expected {
        let unchanged = crate::registry::find(root, &old.name)?.is_some_and(|current| {
            crate::registry::to_json(&current) == crate::registry::to_json(expected)
        });
        if !unchanged {
            return Err(format!(
                "worker `{}` changed while restoring; left it alone",
                display_safe(&old.name, false)
            ));
        }
    }
    // Validate everything before removing the record. Failing afterwards would
    // leave the user with neither a process nor usable metadata.
    if !old.dir.is_dir() {
        return Err(format!(
            "working directory no longer exists: {}",
            display_safe(&old.dir.display().to_string(), false)
        ));
    }
    let harness = cfg.harness(&old.harness).ok_or_else(|| {
        format!(
            "harness `{}` is no longer configured; add it to {}",
            display_safe(&old.harness, false),
            display_safe(
                &crate::util::project_config_path(root).display().to_string(),
                false
            )
        )
    })?;
    let kind = crate::harness::from_name(&harness.name);
    // spawn refuses duplicate records, so free the slot first — but
    // only the incarnation validated above (LC-04). The lock is held,
    // so this is the same record; the identity gate keeps the removal
    // conditional if the locking discipline ever changes.
    if !crate::registry::remove_if_identity(root, old)? {
        return Err(format!(
            "worker `{}` changed while restoring; left it alone",
            display_safe(&old.name, false)
        ));
    }
    drop(lock);
    let result = spawn(
        root,
        cfg,
        tmux,
        &SpawnRequest {
            name: old.name.to_string(),
            harness: harness.name.clone(),
            // A resumed conversation already contains the original task;
            // sending it again would duplicate the prompt. That covers OMP and
            // any harness whose configured `resume_args` replace the prompt.
            // The typed harnesses are handled after the session starts: they
            // keep the task in the record for the dashboard but nothing is
            // typed again.
            task: if resume
                && !fresh
                && !kind.retypes_task_on_resume()
                && (kind.is_omp() || !harness.resume_args.is_empty())
            {
                String::new()
            } else {
                old.task.to_string()
            },
            dir: Some(old.dir.to_path_buf()),
            resume,
            fresh,
            created: Some(old.created),
            incarnation: if preserve_incarnation && !old.incarnation.is_empty() {
                Some(old.incarnation.to_string())
            } else {
                None
            },
            orchestrator: Some(old.orchestrator.to_string()),
            parent: Some(old.parent.to_string()),
            // Restart and restore keep the recorded restrictions. Go through
            // `spec()` so an empty allowlist becomes `none` instead of the
            // empty string, which every consumer reads as unrestricted.
            mx_tools: Some(match old.mx_tools.as_ref() {
                Some(names) => crate::policy::ToolPolicy::from_names(names.iter().cloned()).spec(),
                // `None` means unrestricted. Passing `None` here would mean
                // "inherit from the parent" and silently narrow a worker.
                None => "all".to_string(),
            }),
            objective: old.objective.to_string(),
            model: old.model.to_string(),
            memory_mb: None,
            pending: false,
            approve_timeout_secs: 0,
        },
    );
    match result {
        Ok(mut spawned) => {
            // Resume deliberately sends no prompt, but the record must keep
            // the original task so the dashboard and `list --json` remain
            // useful after the restart. Re-read under the lock: a concurrent
            // kill --forget must not be undone by this metadata fixup.
            if spawned.agent.task != old.task {
                // `update` re-reads under the lock and matches the
                // spawned incarnation (session + created + token), so a
                // concurrent kill --forget or respawn is never undone
                // by this metadata fixup; a terminal live status
                // declines the write inside the closure.
                let saved = crate::registry::update(root, &spawned.agent, |current| {
                    if is_terminal_status(&current.status) {
                        return false;
                    }
                    current.task = old.task.clone();
                    true
                })?;
                if let Some(saved) = saved {
                    spawned.agent.task = saved.task;
                }
            }
            Ok(spawned.agent)
        }
        Err(e) => {
            // Restore the previous record only into the free slot
            // (LC-04): a concurrent spawn in the gap owns the name
            // now. A restore that cannot complete — slot taken, or the
            // write itself failing — is combined with the spawn error
            // and logged, never dropped (LC-09); the spawn error stays
            // the primary message.
            let restore = expected.unwrap_or(old);
            Err(match crate::registry::save_if_absent(root, restore) {
                Ok(true) => e,
                Ok(false) => combined_error(
                    "respawn rollback",
                    "restore the previous record",
                    &e,
                    "skipped: a new record now owns the name",
                ),
                Err(rb) => combined_error(
                    "respawn rollback",
                    "restore the previous record",
                    &e,
                    &format!("failed: {}", display_safe(&rb, false)),
                ),
            })
        }
    }
}

pub(crate) struct Restored {
    pub name: String,
    pub result: Result<String, String>,
}

/// Recreate every worker whose tmux session vanished, parents first, so a
/// reboot can be recovered from the state directory alone.
pub(crate) fn restore(root: &Path, cfg: &Config) -> Result<Vec<Restored>, String> {
    // `list` is already in tree order, so parents still come before children.
    // Sorting by the stored depth broke that for legacy records (depth 0).
    let workers = crate::registry::list(root)?;
    let mut out = Vec::new();
    for worker in workers {
        // SPEC-01 Restore column (LC-02): only `running`/`waiting`/`exited`
        // may be auto-respawned. `pending` is skipped (postponed, not
        // launched) until approve/deny/sweep decides it - filtering here
        // makes the dashboard sweep->restore order safe either way, since
        // an expired pending is denied by the sweep and a live one is
        // never respawned behind the approver's back. Terminals stay
        // skipped, exactly as `is_terminal_status` already classified them.
        if !can_transition(&worker.status, "running", TransitionVia::Restore) {
            continue;
        }
        let handle = tmux_for(&worker);
        match handle.session_state(&worker.session) {
            Ok(true) => continue,
            Ok(false) => {}
            Err(e) => {
                out.push(Restored {
                    name: worker.name.to_string(),
                    result: Err(format!(
                        "cannot check tmux session `{}`: {}",
                        display_safe(&worker.session, false),
                        display_safe(&e, false)
                    )),
                });
                continue;
            }
        }
        // Re-read under the lock: a record that changed or was forgotten
        // while this loop was running must not be respawned from a stale copy.
        let current = {
            let _lock = crate::registry::lock(root)?;
            match crate::registry::find(root, &worker.name)? {
                Some(current)
                    if crate::registry::to_json(&current) == crate::registry::to_json(&worker) =>
                {
                    current
                }
                _ => continue,
            }
        };
        // Re-judge on the record just re-read under lock: it may have
        // become pending/terminal since the listing was taken.
        if !can_transition(&current.status, "running", TransitionVia::Restore) {
            continue;
        }
        let result = respawn_record(
            root,
            cfg,
            &handle,
            &current,
            true,
            false,
            Some(&current),
            // Restore reattaches the same incarnation after a reboot.
            true,
        )
        .map(|w| {
                format!(
                    "{} ({})",
                    display_safe(&w.name, false),
                    display_safe(&w.session, false)
                )
            });
        out.push(Restored {
            name: current.name.to_string(),
            result,
        });
    }
    Ok(out)
}
