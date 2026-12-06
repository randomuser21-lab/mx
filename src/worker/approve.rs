use crate::config::Config;
use crate::registry::Worker;
use crate::tmux::Tmux;
use crate::util::{display_safe, project_state_dir};
use std::path::{Path, PathBuf};
use super::*;

/// `mx worker approve NAME`: launch a worker that was spawned with `--approve`.
///
/// The pending record is removed before the launch — `spawn` refuses a
/// duplicate name — and put back if the launch fails, so one transient error
/// does not cost the operator the request.
pub fn approve(root: &Path, cfg: &Config, tmux: &Tmux, name: &str) -> Result<Spawned, String> {
    // Hold the lock across the status check and the removal: a concurrent
    // `deny`, or a second `approve`, must not slip in between and launch a
    // record that is no longer pending.
    let lock = crate::registry::lock(root)?;
    let pending = crate::registry::find(root, name)?
        .ok_or_else(|| format!("worker `{}` does not exist", display_safe(name, false)))?;
    if &*pending.status != "pending" {
        return Err(format!(
            "worker `{}` is `{}`; only a pending worker can be approved",
            display_safe(name, false),
            display_safe(pending.status_label(), false)
        ));
    }
    let request = SpawnRequest {
        name: pending.name.to_string(),
        harness: pending.harness.to_string(),
        task: pending.task.to_string(),
        dir: Some(pending.dir.to_path_buf()),
        resume: false,
        fresh: false,
        created: Some(pending.created),
        orchestrator: Some(pending.orchestrator.to_string()),
        // `Some("")` is an explicit root: the environment the approver runs
        // in must not reparent the worker to whoever typed the command.
        parent: Some(pending.parent.to_string()),
        prime_session_file: pending.prime_session_file.as_ref().map(|p| p.to_path_buf()),
        prime_session_id: pending.prime_session_id.as_ref().map(|s| s.to_string()),
        mx_tools: pending.mx_tools.as_ref().map(|names| names.join(",")),
        objective: pending.objective.to_string(),
        model: pending.model.to_string(),
        memory_mb: None,
        pending: false,
        approve_timeout_secs: 0,
        hook_args: None,
    };
    crate::registry::remove(root, name)?;
    set_approval_deadline(root, name, None);
    // The launch is slow and takes the lock itself; it must not run under ours.
    drop(lock);
    match spawn(root, cfg, tmux, request) {
        Ok(spawned) => Ok(spawned),
        Err(e) => {
            let _ = crate::registry::save(root, &pending);
            Err(e)
        }
    }
}

/// `mx worker deny NAME [REASON]`: refuse a pending worker. The record stays,
/// marked `denied`, because the interesting question after the fact is who
/// asked for what and why it was refused — not only what ran.
pub fn deny(root: &Path, name: &str, reason: &str) -> Result<Worker, String> {
    // Same lock as `approve`: the pending check and the write are one step, or
    // an approve landing between them would launch a worker this call denies.
    let lock = crate::registry::lock(root)?;
    let mut worker = crate::registry::find(root, name)?
        .ok_or_else(|| format!("worker `{}` does not exist", display_safe(name, false)))?;
    if &*worker.status != "pending" {
        return Err(format!(
            "worker `{}` is `{}`; only a pending worker can be denied",
            display_safe(name, false),
            display_safe(worker.status_label(), false)
        ));
    }
    worker.status = "denied".into();
    worker.updated = crate::util::now_secs();
    if !reason.trim().is_empty() {
        let note = format!("denied: {}", reason.trim());
        crate::log::warning("approve", &note);
    }
    crate::registry::save(root, &worker)?;
    set_approval_deadline(root, name, None);
    drop(lock);
    Ok(worker)
}

/// Where a pending request's deadline lives: a sidecar, not a record field.
///
/// The deadline only means anything while the request is pending, and keeping
/// it out of the record keeps the on-disk shape (and every `Worker` literal)
/// untouched. The file is one decimal u64, removed by approve and deny.
pub(crate) fn approval_file(root: &Path, name: &str) -> PathBuf {
    project_state_dir(root).join("approvals").join(name)
}

pub(crate) fn set_approval_deadline(root: &Path, name: &str, deadline: Option<u64>) {
    let path = approval_file(root, name);
    match deadline {
        Some(deadline) => {
            if let Some(dir) = path.parent() {
                let _ = crate::util::ensure_dir(dir);
            }
            let _ = crate::util::atomic_write(&path, &deadline.to_string());
        }
        None => {
            let _ = std::fs::remove_file(path);
        }
    }
}

pub(crate) fn approval_deadline(root: &Path, name: &str) -> Option<u64> {
    std::fs::read_to_string(approval_file(root, name))
        .ok()
        .and_then(|text| text.trim().parse().ok())
}

/// Deny pending workers whose approval deadline has passed. Called from the
/// status refresh, so a request nobody answers stops being pending instead of
/// waiting forever.
///
/// The deadline is the one resolved at spawn time and kept beside the record
/// (`.mx/approvals/NAME`); the config value is the fallback for a request that
/// has no sidecar. Returns the names it denied, so a caller can say so.
pub fn sweep_approvals(root: &Path, cfg: &Config, workers: &mut [Worker]) -> Vec<String> {
    let fallback = cfg.general.approve_timeout_secs;
    let now = crate::util::now_secs();
    let mut denied = Vec::new();
    for worker in workers.iter_mut() {
        if &*worker.status != "pending" {
            continue;
        }
        let deadline = match approval_deadline(root, &worker.name) {
            Some(deadline) => deadline,
            None if fallback == 0 => continue,
            None => worker.updated.saturating_add(fallback),
        };
        if now < deadline {
            continue;
        }
        // Deny through a locked re-read: the snapshot was loaded before this
        // lock, so a concurrent approve/kill must not be clobbered. `update`
        // re-finds under the lock, matches identity, and only writes when the
        // live record is still pending.
        match crate::registry::update(root, worker, |live| {
            if &*live.status != "pending" {
                return false;
            }
            live.status = "denied".into();
            true
        }) {
            Ok(Some(fresh)) => {
                crate::log::warning(
                    "approve",
                    &format!(
                        "worker `{}` was not approved in time and is denied",
                        display_safe(&worker.name, false)
                    ),
                );
                set_approval_deadline(root, &worker.name, None);
                denied.push(worker.name.to_string());
                // Keep the caller's snapshot truthful about what was persisted.
                *worker = fresh;
            }
            // Gone, replaced, or no longer pending: nothing to deny.
            Ok(None) => {}
            Err(e) => crate::log::warning("approve sweep save", &e),
        }
    }
    denied
}
