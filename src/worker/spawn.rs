use super::{SpawnRequest, Spawned, check_name, session_slug, session_name, resolve_working_dir, resolve_harness, resolve_lineage, resolve_tools, resolve_objective, build_brief, build_record, set_approval_deadline, build_envs, start_session, post_session_warnings, MachineVars, launch_vars};
use crate::config::Config;
use crate::registry::Worker;
use crate::tmux::Tmux;
use crate::util::display_safe;
use std::path::Path;

/// The two name collisions a spawn refuses, over one registry snapshot.
///
/// The spawn body runs this twice: on the snapshot the caller listed, and
/// again under the lock once the mcp hook has run outside it, so the
/// check-then-create sequence stays one transaction.
pub(crate) fn check_spawn_collisions(
    existing: &[Worker],
    name: &str,
    session: &str,
) -> Result<(), String> {
    if existing.iter().any(|a| &*a.name == name) {
        return Err(format!("worker `{name}` already exists"));
    }
    if let Some(occupant) = existing.iter().find(|a| &*a.session == session) {
        return Err(format!(
            "session `{}` is already used by `{}`; choose a more distinctive name",
            display_safe(session, false),
            display_safe(&occupant.name, false)
        ));
    }
    Ok(())
}

pub(crate) fn spawn(
    root: &Path,
    cfg: &Config,
    tmux: &Tmux,
    request: &SpawnRequest,
) -> Result<Spawned, String> {
    // Serialise the check-then-create sequence: two concurrent spawns of the
    // same name would otherwise both pass the duplicate check.
    let lock = crate::registry::lock(root)?;
    // One listing answers the duplicate-name check, the session-occupant
    // check, orchestrator inference and the depth: a spawn used to list the
    // registry three times, which was 170 ms of a 360 ms spawn at 1000
    // workers.
    let existing = crate::registry::list(root)?;
    spawn_with_existing(root, cfg, tmux, request, &existing, lock)
}

/// The body of `spawn`, over a registry snapshot the caller already holds.
///
/// The caller passes the lock it took before the listing; the body drops it at
/// the same three points `spawn` always did, so neither the MCP wiring nor the
/// launch ever runs under the flock. `spawn_team` lists again under each
/// member's lock before calling this, so the snapshot is fresh at the moment
/// the collision check runs.
pub(crate) fn spawn_with_existing(
    root: &Path,
    cfg: &Config,
    tmux: &Tmux,
    request: &SpawnRequest,
    existing: &[Worker],
    lock: crate::registry::RegistryLock,
) -> Result<Spawned, String> {
    let name = request.name.trim();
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
    check_spawn_collisions(existing, name, &session)?;
    // The name is free, so any status channel still on disk is a report from an
    // earlier incarnation (a restart removes the record, not the channel). Its
    // timestamp can tie with the record written below, and the merge applies a
    // channel that is not older — which would make the new worker read `done`
    // before it ran. Consume it here, whatever path is claiming the name.
    let _ = std::fs::remove_file(crate::registry::status_channel(root, name));
    if tmux.has_session(&session) {
        return Err(format!(
            "tmux session `{}` already exists but is not tracked; close it or choose another name",
            display_safe(&session, false)
        ));
    }

    let dir = resolve_working_dir(request.dir.as_deref().unwrap_or(root))?;
    let harness = resolve_harness(cfg, &request.harness, &request.model)?;
    let task = request.task.trim().to_string();
    // Configured aliases such as `prime-fast` resolve through the same
    // classifier as the built-in name; an exact match skipped identity
    // tracking and resume for every alias.
    let kind = crate::harness::from_name(&harness.name);
    let (orchestrator, parent, depth) = resolve_lineage(cfg, tmux, request, name, existing)?;
    let mx_tools = resolve_tools(root, request.mx_tools.as_deref(), &parent)?;
    let (objective_slug, objective_doc) = resolve_objective(root, &request.objective);
    // A missing objective document is not a spawn failure (the brief says
    // so and the record still carries the slug), but the caller must hear
    // it at creation instead of discovering an empty goal later. This is
    // a pre-session warning: computing it here, before the pending
    // branch, means a pending-approval record carries it too instead of
    // the empty warnings that branch used to return, and post-session
    // warnings are appended after it on the launched path.
    // `objective::read` is `None` only when no readable document exists,
    // so a present but empty objective stays warning-free.
    let mut warnings = Vec::new();
    if !objective_slug.is_empty() && crate::objective::read(root, &objective_slug).is_none() {
        warnings.push(format!(
            "objective `{}` has no document yet (not written yet): write it with `mx objective write {}` or this worker gets no shared goal text",
            display_safe(&objective_slug, false),
            display_safe(&objective_slug, false)
        ));
    }
    // One `MachineVars` per spawn: the brief and the command line must expand
    // `{home}`/`{uid}`/`{runtime}` from the same values, not from a second
    // computation that could drift (the brief used to pass them as `""`).
    let machine = MachineVars::new();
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
        &machine,
    );

    // `--approve`: the request is validated and recorded, then stops here. No
    // MCP wiring is written and no session is created, so a denied worker
    // leaves nothing behind but the record the audit needs.
    if request.pending {
        let mut agent = build_record(
            request,
            name,
            &harness.name,
            &task,
            &dir,
            &session,
            &orchestrator,
            &parent,
            depth,
            &tmux.socket,
            &mx_tools,
            &objective_slug,
            crate::util::now_secs(),
        );
        // The deadline is resolved here, not in the sweep: the per-spawn
        // `--approve-timeout` must survive a restart of the dashboard, and the
        // sweep only ever reads it back.
        let timeout = if request.approve_timeout_secs == 0 {
            cfg.general.approve_timeout_secs
        } else {
            request.approve_timeout_secs
        };
        // LC-09: a pending record whose deadline could not be written
        // must fail the spawn here, before the record exists, instead
        // of leaving a pending worker the sweep can only expire by its
        // fallback guess.
        set_approval_deadline(
            root,
            name,
                        // Saturating: `--approve-timeout 18446744073709551615` used to
            // panic on the add; past u64::MAX the deadline is "never".
            (timeout > 0).then(|| crate::util::now_secs().saturating_add(timeout)),
        )?;
        agent.status = "pending".into();
        crate::registry::save(root, &agent)?;
        drop(lock);
        return Ok(Spawned { agent, warnings });
    }

    // The MCP wiring is an external process: it must not run under the flock,
    // or a slow setup queues every registry writer behind it. The lock goes for
    // the wiring and comes back for the record, and the collisions are
    // re-checked under it so the check-then-create sequence stays one
    // transaction.
    drop(lock);
    let mcp = crate::mcpconfig::setup_in(
        root,
        &harness.name,
        name,
        &parent,
        &dir,
        &tmux.socket,
        &mx_tools,
    )?;
    let lock = crate::registry::lock(root)?;
    let existing = crate::registry::list(root)?;
    check_spawn_collisions(&existing, name, &session)?;
    // Re-check the tmux gap: a session created while the lock was dropped for
    // the MCP wiring must not surface as a confusing new-session failure.
    if tmux.has_session(&session) {
        return Err(format!(
            "tmux session `{}` already exists but is not tracked; close it or choose another name",
            display_safe(&session, false)
        ));
    }
    let plan = kind.driver.spawn_plan(&crate::harness::HarnessCtx {
        worker: name,
        parent: &parent,
        root,
        dir: &dir,
        socket: &tmux.socket,
        policy: &mx_tools,
        session: &session,
        resume: request.resume,
        fresh: request.fresh,
    })?;
    let command_args = [mcp.args, plan.args].concat();
    // The same `machine` the brief above used, through the one constructor
    // `harness_binary` shares with doctor/config/the missing-binary hint, so a
    // prediction outside a spawn expands `{home}`/`{uid}`/`{runtime}` exactly
    // as here.
    let vars = launch_vars(
        name,
        &task,
        dir.to_str().unwrap_or(""),
        &session,
        &orchestrator,
        &parent,
        root.to_str().unwrap_or(""),
        &brief_text,
        &request.model,
        // Session options belong before the prompt: OMP stops parsing its
        // flags after the positional message.
        &command_args,
        &machine,
        &objective_slug,
        &objective_doc,
    );
    // `resume_args` is the configured resume mode.
    let resume_command = request.resume && !request.fresh && !harness.resume_args.is_empty();
    let command = if resume_command {
        harness.build_resume_command(&vars)
    } else {
        harness.build_command(&vars)
    };

    let envs = build_envs(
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
    let now = crate::util::now_secs();
    let agent = build_record(
        request,
        name,
        &harness.name,
        &task,
        &dir,
        &session,
        &orchestrator,
        &parent,
        depth,
        &tmux.socket,
        &mx_tools,
        &objective_slug,
        now,
    );
    // Write the record while the lock is still held: the name is reserved
    // before the lock goes, so a concurrent spawn of the same name still fails
    // its duplicate check.
    if let Err(e) = crate::registry::save(root, &agent) {
        return Err(format!(
            "cannot save agent state: {}",
            display_safe(&e, false)
        ));
    }
    // The flock must not cover the launch: `tmux new-session` starts the
    // harness process and can block for seconds, which used to queue every
    // other registry writer behind the slowest spawn.
    drop(lock);
    start_session(
        root, cfg, tmux, harness, &session, &dir, &command, &envs, &agent,
    )?;
    warnings.extend(post_session_warnings(
        root,
        cfg,
        tmux,
        &session,
        &orchestrator,
        kind,
        &task,
        request.resume,
        request.fresh,
        &brief_text,
        &harness.name,
        &agent.name,
    ));
    Ok(Spawned { agent, warnings })
}
