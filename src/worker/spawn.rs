use crate::backend::Backend;
use crate::config::{Config, Vars};
use crate::registry::Worker;
use crate::tmux::Tmux;
use crate::util::display_safe;
use std::path::Path;
use super::*;

/// The two name collisions a spawn refuses, over one registry snapshot.
///
/// The spawn body runs this twice: on the snapshot the caller listed, and
/// again under the lock once the mcp hook has run outside it, so the
/// check-then-create sequence stays one transaction.
pub(crate) fn check_spawn_collisions(existing: &[Worker], name: &str, session: &str) -> Result<(), String> {
    if existing.iter().any(|a| &*a.name == name) {
        return Err(format!("worker `{}` already exists", name));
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

pub fn spawn(
    root: &Path,
    cfg: &Config,
    tmux: &Tmux,
    mut request: SpawnRequest,
) -> Result<Spawned, String> {
    // A spawn hook is an external process with side effects of its own, so a
    // spawn that validation will refuse must not trigger it. When a hook is
    // declared, the cheap validation runs first against a lock-free snapshot:
    // an invalid name, harness or collision is rejected before the plugin
    // sees the request. The authoritative check-then-create sequence under the
    // flock below is unchanged; this pre-check only decides whether to call
    // the hook at all.
    if !request.pending && request.hook_args.is_none() && spawn_hook_declared(cfg, &request) {
        let name = request.name.trim();
        check_name(name)?;
        resolve_harness(cfg, &request.harness, &request.model)?;
        let session = session_name(cfg, &session_slug(name, 36));
        check_spawn_collisions(&crate::registry::list(root)?, name, &session)?;
        if tmux.has_session(&session) {
            return Err(format!(
                "tmux session `{}` already exists but is not tracked; close it or choose another name",
                display_safe(&session, false)
            ));
        }
    }
    // The spawn hook is an external process: it runs before the flock, so a
    // slow plugin can never queue the registry behind it. A caller that ran it
    // earlier (restart before the kill) hands the answer over so it is not
    // run twice. A pending worker is only a record: the hook belongs to the
    // real launch, so `approve` runs it once instead of here and again there.
    let hook_args = if request.pending {
        None
    } else {
        match request.hook_args.take() {
            Some(args) => Some(args),
            None => spawn_hook_args_for(cfg, root, tmux.socket(), &request)?,
        }
    };
    // Serialise the check-then-create sequence: two concurrent spawns of the
    // same name would otherwise both pass the duplicate check.
    let lock = crate::registry::lock(root)?;
    // One listing answers the duplicate-name check, the session-occupant
    // check, orchestrator inference and the depth: a spawn used to list the
    // registry three times, which was 170 ms of a 360 ms spawn at 1000
    // workers.
    let existing = crate::registry::list(root)?;
    spawn_with_existing(root, cfg, tmux, request, &existing, lock, hook_args)
}

/// The body of `spawn`, over a registry snapshot the caller already holds.
///
/// The caller passes the lock it took before the listing; the body drops it at
/// the same three points `spawn` always did, so neither the mcp hook nor the
/// launch ever runs under the flock. `spawn_team` lists again under each
/// member's lock before calling this, so the snapshot is fresh at the moment
/// the collision check runs.
pub(crate) fn spawn_with_existing(
    root: &Path,
    cfg: &Config,
    tmux: &Tmux,
    request: SpawnRequest,
    existing: &[Worker],
    lock: crate::registry::RegistryLock,
    hook_args: Option<Vec<String>>,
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
            "invalid session name `{}`: use only letters, digits, - and _",
            session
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

    let dir = resolve_working_dir(request.dir.clone().unwrap_or_else(|| root.to_path_buf()))?;
    let harness = resolve_harness(cfg, &request.harness, &request.model)?;
    let task = request.task.trim().to_string();
    // Configured aliases such as `prime-fast` resolve through the same
    // classifier as the built-in name; an exact match skipped identity
    // tracking and resume for every alias.
    let kind = crate::harness::HarnessKind::from_name(&harness.name);
    let is_prime = is_prime_harness(&harness.name);
    let (prime_session_file, prime_session_id, prime_resume) = prime_state(&request, is_prime);
    let (orchestrator, parent, depth) = resolve_lineage(cfg, tmux, &request, name, existing)?;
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

    // `--approve`: the request is validated and recorded, then stops here. No
    // MCP wiring is written and no session is created, so a denied worker
    // leaves nothing behind but the record the audit needs.
    if request.pending {
        let mut agent = build_record(
            &request,
            name,
            &harness.name,
            &task,
            &dir,
            &session,
            &orchestrator,
            &parent,
            depth,
            tmux.socket(),
            prime_session_file,
            prime_session_id,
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
        set_approval_deadline(
            root,
            name,
            (timeout > 0).then(|| crate::util::now_secs() + timeout),
        );
        agent.status = "pending".into();
        crate::registry::save(root, &agent)?;
        drop(lock);
        return Ok(Spawned {
            agent,
            warnings: Vec::new(),
        });
    }

    // `hooks.mcp` is an external process: it must not run under the flock, or
    // a slow plugin queues every registry writer behind it. The lock goes for
    // the wiring and comes back for the record, and the collisions are
    // re-checked under it so the check-then-create sequence stays one
    // transaction.
    drop(lock);
    let mcp = crate::mcpconfig::setup_for(
        root,
        cfg,
        &harness.name,
        name,
        &parent,
        &dir,
        tmux.socket(),
        &mx_tools,
    )?;
    let lock = crate::registry::lock(root)?;
    let existing = crate::registry::list(root)?;
    check_spawn_collisions(&existing, name, &session)?;
    let mut plan = kind.driver().spawn_plan(&crate::harness::HarnessCtx {
        worker: name,
        parent: &parent,
        root,
        dir: &dir,
        socket: tmux.socket(),
        policy: &mx_tools,
        session: &session,
        resume: request.resume,
        fresh: request.fresh,
    })?;
    // A plugin named after the harness adds arguments to the launch argv: the
    // driver's own flags (`--session-dir`, `--socket`) must survive, or a
    // resumed worker would not find its session.
    if let Some(args) = hook_args {
        plan.args.extend(args);
    }
    let command_args = [mcp.args.clone(), plan.args].concat();
    let prime_file_text = prime_session_file
        .as_ref()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default();
    let prime_id_text = prime_session_id.clone().unwrap_or_default();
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
        // Session options belong before the prompt: OMP stops parsing its
        // flags after the positional message.
        mcp_args: &command_args,
        prime_session_file: &prime_file_text,
        prime_session_id: &prime_id_text,
        home: &crate::util::home_dir()
            .map(|h| h.display().to_string())
            .unwrap_or_default(),
        uid: &crate::util::uid().to_string(),
        runtime: &crate::util::runtime_dir(),
        objective: &objective_slug,
        objective_text: &objective_doc,
    };
    // `resume_args` is the configured resume mode, except for Prime: it resumes
    // only once a session file was discovered, and a missing one must fall back
    // to a fresh launch instead of `--resume ''`.
    let resume_command = request.resume
        && !request.fresh
        && if kind.status_source() == crate::harness::StatusSource::PrimeRoster {
            prime_resume
        } else {
            !harness.resume_args.is_empty()
        };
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
        tmux.socket(),
        &mx_tools,
    );
    let now = crate::util::now_secs();
    let agent = build_record(
        &request,
        name,
        &harness.name,
        &task,
        &dir,
        &session,
        &orchestrator,
        &parent,
        depth,
        tmux.socket(),
        prime_session_file,
        prime_session_id,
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
    start_session(root, cfg, tmux, harness, &session, &dir, &command, &envs, &agent)?;
    let mut warnings = post_session_warnings(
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
    );
    if let Some(spawned) = record_prime_identity(root, harness, &agent, is_prime, &mut warnings)? {
        return Ok(spawned);
    }
    Ok(Spawned { agent, warnings })
}
