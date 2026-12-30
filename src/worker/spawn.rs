use super::{
    build_brief, build_envs, build_record, check_name, launch_vars, opening, post_session_warnings,
    reserved_sessions, resolve_harness, resolve_lineage, resolve_objective, resolve_working_dir,
    session_name, session_slug, set_approval_deadline, start_session, undo_launch, MachineVars,
    SpawnRequest, Spawned,
};
use crate::config::Config;
use crate::registry::Worker;
use crate::tmux::Tmux;
use crate::util::display_safe;
use std::path::Path;

/// The two name collisions a spawn refuses, over one registry snapshot.
///
/// The spawn body runs this inside the registry lock, before the record is
/// written, so the check-then-create sequence stays one transaction. The
/// record a relaunch replaces does not collide with itself.
fn check_spawn_collisions(
    existing: &[Worker],
    previous: Option<&Worker>,
    name: &str,
    session: &str,
) -> Result<(), String> {
    let mut others = existing
        .iter()
        .filter(|a| !previous.is_some_and(|p| a.name == p.name && a.same_incarnation(p)));
    if others.clone().any(|a| &*a.name == name) {
        return Err(format!("worker `{name}` already exists; choose another name, or remove it with `mx worker kill {name} --forget`"));
    }
    if let Some(occupant) = others.find(|a| &*a.session == session) {
        return Err(format!(
            "session `{}` is already used by `{}`; choose a more distinctive name",
            display_safe(session, false),
            display_safe(&occupant.name, false)
        ));
    }
    Ok(())
}

pub(crate) fn reserved_error(name: &str) -> String {
    format!(
        "worker name `{}` is reserved by a team that is still starting; choose another name",
        display_safe(name, false)
    )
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
    // A relaunch needs no such check: a team does not reserve the name of a
    // record that exists.
    let session = session_name(cfg, &session_slug(request.name.trim(), 36));
    if reserved_sessions(root).contains(&session) {
        return Err(reserved_error(request.name.trim()));
    }
    // One listing answers the duplicate-name check, the session-occupant
    // check, orchestrator inference and the depth: a spawn used to list the
    // registry three times, which was 170 ms of a 360 ms spawn at 1000
    // workers.
    let existing = crate::registry::list(root)?;
    spawn_with_existing(root, cfg, tmux, request, &existing, lock)
}

/// A launch that takes over a record instead of creating one.
///
/// The caller read `previous` under the registry lock it hands to [`launch`],
/// so that record is still the one on disk when it is replaced. It is never
/// removed on the way: a crash at any point leaves a record that `restart` and
/// `restore` can work from.
pub(crate) struct Relaunch<'a> {
    pub previous: &'a Worker,
    /// The session of `previous` is still open: close it, but only once
    /// everything that can fail before that has succeeded.
    pub close: bool,
}

/// The body of `spawn`, over a registry snapshot the caller already holds.
///
/// The caller passes the lock it took before the listing; the body holds it
/// across the collision checks and the record write, and drops it before the
/// launch: `tmux new-session` starts the harness and must never run under the
/// flock. `spawn_team` calls this for its members, whose names it reserved, so
/// that [`spawn`] and its reservation check are for everybody else.
pub(crate) fn spawn_with_existing(
    root: &Path,
    cfg: &Config,
    tmux: &Tmux,
    request: &SpawnRequest,
    existing: &[Worker],
    lock: crate::registry::RegistryLock,
) -> Result<Spawned, String> {
    launch(root, cfg, tmux, request, existing, lock, None)
}

/// Spawn or relaunch a worker (see [`spawn_with_existing`] for the lock).
pub(crate) fn launch(
    root: &Path,
    cfg: &Config,
    tmux: &Tmux,
    request: &SpawnRequest,
    existing: &[Worker],
    lock: crate::registry::RegistryLock,
    relaunch: Option<&Relaunch<'_>>,
) -> Result<Spawned, String> {
    let previous = relaunch.map(|r| r.previous);
    // The open session this launch closes itself, further down.
    let closing = relaunch.filter(|r| r.close).map(|r| &*r.previous.session);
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
    check_spawn_collisions(existing, previous, name, &session)?;
    // The name is free or taken over, so any status channel still on disk is a
    // report from an earlier incarnation. Its
    // timestamp can tie with the record written below, and the merge applies a
    // channel that is not older — which would make the new worker read `done`
    // before it ran. Consume it here, whatever path is claiming the name.
    let stale_channel = crate::registry::status_channel(root, name);
    if let Err(e) = std::fs::remove_file(&stale_channel) {
        if e.kind() != std::io::ErrorKind::NotFound {
            crate::log::warning(
                "spawn",
                &format!(
                    "cannot remove stale status channel {}: {}",
                    display_safe(&stale_channel.to_string_lossy(), false),
                    display_safe(&e.to_string(), false)
                ),
            );
        }
    }
    if closing != Some(&*session) && tmux.has_session(&session) {
        return Err(format!(
            "tmux session `{}` already exists but is not tracked; close it or choose another name",
            display_safe(&session, false)
        ));
    }

    let dir = resolve_working_dir(request.dir.as_deref().unwrap_or(root))?;
    let harness = resolve_harness(cfg, &request.harness, &request.model, root)?;
    let task = request.task.trim().to_string();
    // Configured aliases such as `prime-fast` resolve through the same
    // classifier as the built-in name; an exact match skipped identity
    // tracking and resume for every alias.
    let kind = crate::harness::from_name(&harness.name);
    let opening = opening(root, harness, &dir, &session, request, previous, existing);
    let (orchestrator, parent, depth) = resolve_lineage(cfg, tmux, request, name, existing)?;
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
        &opening.prompt,
        &dir,
        &session,
        &orchestrator,
        &parent,
        root,
        &objective_slug,
        &objective_doc,
        &machine,
    );

    // `--approve`: the request is validated and recorded, then stops here. No
    // session is created, so a denied worker leaves nothing behind but the
    // record the audit needs.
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
        return Ok(Spawned {
            agent,
            warnings,
            undelivered: None,
        });
    }

    let plan = kind.driver.spawn_plan(&crate::harness::HarnessCtx {
        worker: name,
        root,
        dir: &dir,
        session: &session,
        command: &harness.command,
        args: &harness.args,
        conversation: opening.driver_id(),
        resume: opening.resume && !opening.by_resume_args,
    })?;
    // Nothing is prepended any more: the command line is exactly the plan.
    let command_args = plan.args;
    // The same `machine` the brief above used, through the one constructor
    // `harness_binary` shares with doctor/config/the missing-binary hint, so a
    // prediction outside a spawn expands `{home}`/`{uid}`/`{runtime}` exactly
    // as here.
    let vars = launch_vars(
        name,
        &opening.prompt,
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
    let command = if opening.by_resume_args {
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
    );
    crate::tmux::check_launch_size(&command, &envs)?;
    let now = crate::util::now_secs();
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
        &objective_slug,
        now,
    );
    if opening.prompt.is_empty() {
        // Nothing was asked of it yet, whatever task it once had.
        agent.status = "waiting".into();
    }
    // A harness that refuses a prompt argument gets it typed once it is up. Not
    // on a resume: the saved conversation has it, and typing it again would
    // duplicate it.
    let typed = kind.task_delivery() == crate::harness::TaskDelivery::Keys
        && !opening.prompt.is_empty()
        && !opening.resume;
    agent.launch.starting = Some(now);
    agent.launch.undelivered = typed;
    agent.launch.conversation.clone_from(&opening.conversation);
    // Write the record while the lock is still held: the name is reserved
    // before the lock goes, so a concurrent spawn of the same name still fails
    // its duplicate check.
    let saved = match previous {
        None => crate::registry::save(root, &agent).map(|()| true),
        // No event yet: a launch that fails puts `previous` back.
        Some(previous) => crate::registry::replace_quietly(root, previous, &agent),
    };
    match saved {
        Ok(true) => {}
        Ok(false) => {
            return Err(format!(
                "worker `{}` changed while it was being relaunched; left it alone",
                display_safe(name, false)
            ))
        }
        Err(e) => {
            return Err(format!(
                "cannot save agent state: {}",
                display_safe(&e, false)
            ))
        }
    }
    if let Some(open) = closing {
        if let Err(e) = tmux.kill_session(open) {
            return Err(undo_launch(root, &agent, previous, &e));
        }
    }
    if let Some(warning) = &opening.started_over {
        crate::log::warning("restart", warning);
    }
    // The flock must not cover the launch: `tmux new-session` starts the
    // harness process and can block for seconds, which used to queue every
    // other registry writer behind the slowest spawn.
    drop(lock);
    let mut agent = start_session(
        root, cfg, tmux, harness, &session, &dir, &command, &envs, &agent, previous,
    )
    .map_err(|e| match closing {
        // The old harness cannot be brought back, so no failure from here on
        // may read as "the old worker is still running" (LC-03).
        Some(_) => format!(
            "{e}; the previous tmux session had already been stopped before the relaunch failed, so the old harness is not running"
        ),
        None => e,
    })?;
    let (notes, undelivered) = post_session_warnings(
        root,
        cfg,
        tmux,
        &session,
        &orchestrator,
        kind,
        typed.then_some(&*opening.prompt),
        &brief_text,
        &harness.name,
        &agent.name,
    );
    warnings.extend(notes);
    if typed && undelivered.is_none() {
        match crate::registry::update(root, &agent, |live| {
            std::mem::take(&mut live.launch.undelivered)
        }) {
            Ok(Some(live)) => agent = live,
            // Settled or removed meanwhile, or cleared by a message.
            Ok(None) => agent.launch.undelivered = false,
            Err(e) => crate::log::warning("spawn", &display_safe(&e, false)),
        }
    }
    Ok(Spawned {
        agent,
        warnings,
        undelivered,
    })
}
