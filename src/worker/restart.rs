use crate::config::Config;
use crate::registry::Worker;
use crate::tmux::Tmux;
use crate::util::display_safe;
use std::path::{Path, PathBuf};
use super::*;

/// What a restart may replace. `None`/`false` keeps the recorded value.
pub struct RestartOptions {
    pub fresh: bool,
    pub mx_tools: Option<String>,
    pub model: Option<String>,
}

pub fn restart(root: &Path, cfg: &Config, name: &str, fresh: bool) -> Result<Worker, String> {
    let options = RestartOptions {
        fresh,
        mx_tools: None,
        model: None,
    };
    restart_with(root, cfg, name, options)
}

/// Restart a worker with the requested replacements. An omitted option keeps
/// the recorded value; a failure leaves the live harness running.
pub fn restart_with(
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
    let mut candidate = original.clone();
    if let Some(spec) = mx_tools {
        let policy = crate::policy::ToolPolicy::parse(&spec)?;
        candidate.mx_tools = if policy.is_unrestricted() {
            None
        } else {
            Some(policy.names().iter().map(|n| n.to_string()).collect())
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
            "harness `{}` is no longer configured; edit .mx/config.toml",
            display_safe(&candidate.harness, false)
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
    // Run the spawn hook before the kill: a refusal or timeout must leave the
    // live harness running, not a dead session with a restored record. Build
    // the request the hook expects from the record being restarted.
    let hook_request = SpawnRequest {
        name: candidate.name.to_string(),
        harness: candidate.harness.to_string(),
        dir: Some(candidate.dir.to_path_buf()),
        resume: true,
        fresh,
        parent: Some(candidate.parent.to_string()),
        model: candidate.model.to_string(),
        ..SpawnRequest::default()
    };
    let hook_args = spawn_hook_args_for(cfg, root, &target.socket, &hook_request)?;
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
    let result = respawn_record(root, cfg, &target, &candidate, true, fresh, Some(&original), hook_args);
    if result.is_err() {
        // Never persist a policy change from a restart that failed,
        // and never overwrite a record another process created in the gap.
        let _lock = crate::registry::lock(root)?;
        if crate::registry::find(root, &original.name)?.is_none() {
            let _ = crate::registry::save(root, &original);
        }
    }
    result
}
/// Recreate a worker from its saved record, without touching a live session.
/// Used by restart and by restore after a reboot.
#[allow(clippy::too_many_arguments)]
pub(crate) fn respawn_record(
    root: &Path,
    cfg: &Config,
    tmux: &Tmux,
    old: &Worker,
    resume: bool,
    fresh: bool,
    expected: Option<&Worker>,
    hook_args: Option<Vec<String>>,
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
            "harness `{}` is no longer configured; edit .mx/config.toml",
            display_safe(&old.harness, false)
        )
    })?;
    let kind = crate::harness::HarnessKind::from_name(&harness.name);
    let prime_resume = !fresh
        && is_prime_harness(&harness.name)
        && old
            .prime_session_file
            .as_ref()
            .is_some_and(|file| file.is_file());
    // spawn refuses duplicate records, so free the slot first.
    crate::registry::remove(root, &old.name)?;
    drop(lock);
    let result = spawn(
        root,
        cfg,
        tmux,
        SpawnRequest {
            name: old.name.to_string(),
            harness: harness.name.clone(),
            // A resumed conversation already contains the original task;
            // sending it again would duplicate the prompt. That covers OMP,
            // Prime, and any harness whose configured `resume_args` replace the
            // prompt. The typed harnesses are handled after the session starts:
            // they keep the task in the record for the dashboard but nothing is
            // typed again.
            task: if resume
                && !fresh
                && !kind.retypes_task_on_resume()
                && (kind.is_omp()
                    || prime_resume
                    // Prime is excluded: its fallback to a fresh launch must
                    // keep the task.
                    || (kind.status_source() != crate::harness::StatusSource::PrimeRoster
                        && !harness.resume_args.is_empty()))
            {
                String::new()
            } else {
                old.task.to_string()
            },
            dir: Some(old.dir.to_path_buf()),
            resume,
            fresh,
            created: Some(old.created),
            orchestrator: Some(old.orchestrator.to_string()),
            parent: Some(old.parent.to_string()),
            prime_session_file: if prime_resume {
                old.prime_session_file.clone().map(PathBuf::from)
            } else {
                None
            },
            prime_session_id: if prime_resume {
                old.prime_session_id.clone().map(|id| id.to_string())
            } else {
                None
            },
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
            hook_args,
        },
    );
    match result {
        Ok(mut spawned) => {
            // Resume deliberately sends no prompt, but the record must keep
            // the original task so the dashboard and `list --json` remain
            // useful after the restart. Re-read under the lock: a concurrent
            // kill --forget must not be undone by this metadata fixup.
            if spawned.agent.task != old.task {
                let _lock = crate::registry::lock(root)?;
                if let Some(mut current) = crate::registry::find(root, &spawned.agent.name)? {
                    if current.created == spawned.agent.created
                        && current.session == spawned.agent.session
                        && !is_terminal_status(&current.status)
                    {
                        current.task = old.task.clone();
                        crate::registry::save(root, &current)?;
                        spawned.agent.task = old.task.clone();
                    }
                }
            }
            Ok(spawned.agent)
        }
        Err(e) => {
            // Restore the old record only if the slot is still free. A
            // concurrent spawn in the gap owns the name now.
            if crate::registry::find(root, &old.name)?.is_none() {
                let _ = crate::registry::save(root, old);
            }
            Err(e)
        }
    }
}

pub struct Restored {
    pub name: String,
    pub result: Result<String, String>,
}

/// Recreate every worker whose tmux session vanished, parents first, so a
/// reboot can be recovered from the state directory alone.
pub fn restore(root: &Path, cfg: &Config) -> Result<Vec<Restored>, String> {
    // `list` is already in tree order, so parents still come before children.
    // Sorting by the stored depth broke that for legacy records (depth 0).
    let workers = crate::registry::list(root)?;
    let mut out = Vec::new();
    for worker in workers {
        if is_terminal_status(&worker.status) {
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
        if is_terminal_status(&current.status) {
            continue;
        }
        let result =
            respawn_record(root, cfg, &handle, &current, true, false, Some(&current), None).map(|w| {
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
