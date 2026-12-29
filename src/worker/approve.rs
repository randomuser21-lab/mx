use super::{combined_error, spawn, SpawnRequest, Spawned};
use crate::config::Config;
use crate::registry::{can_transition, TransitionVia, Worker};
use crate::tmux::Tmux;
use crate::util::{display_safe, project_state_dir};
use std::path::{Path, PathBuf};

/// `mx worker approve NAME`: launch a worker that was spawned with `--approve`.
///
/// The pending record is removed before the launch — `spawn` refuses a
/// duplicate name — and put back if the launch fails, so one transient error
/// does not cost the operator the request.
pub(crate) fn approve(
    root: &Path,
    cfg: &Config,
    tmux: &Tmux,
    name: &str,
) -> Result<Spawned, String> {
    // Hold the lock across the status check and the removal: a concurrent
    // `deny`, or a second `approve`, must not slip in between and launch a
    // record that is no longer pending.
    let lock = crate::registry::lock(root)?;
    let pending = crate::registry::find(root, name)?
        .ok_or_else(|| format!("worker `{}` does not exist", display_safe(name, false)))?;
    // The Approve row of the transition matrix (SPEC-01 §4) is the only
    // place that says a pending request may launch: this path mints the
    // worker's record instead of writing its status, so it asks the matrix
    // for the verdict rather than repeating `status == "pending"`.
    if !can_transition(&pending.status, "running", TransitionVia::Approve) {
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
        // Approving launches the SAME pending incarnation: keep its token
        // (empty on a legacy pending record, which `build_record` mints).
        incarnation: Some(pending.incarnation.to_string()),
        orchestrator: Some(pending.orchestrator.to_string()),
        // `Some("")` is an explicit root: the environment the approver runs
        // in must not reparent the worker to whoever typed the command.
        parent: Some(pending.parent.to_string()),
        objective: pending.objective.to_string(),
        model: pending.model.to_string(),
        memory_mb: None,
        pending: false,
        approve_timeout_secs: 0,
    };
    let deadline = approval_deadline(root, name);
    // Remove only the pending incarnation just found (LC-04). The lock
    // is held across the check and the removal, so this cannot race a
    // deny or a second approve; the identity gate keeps the removal
    // honest if that ever changes.
    if !crate::registry::remove_if_identity(root, &pending)? {
        return Err(format!(
            "worker `{}` changed before it could be approved; left it alone",
            display_safe(name, false)
        ));
    }
    if let Err(rb) = set_approval_deadline(root, name, None) {
        // The deadline could not be cleared, so the approval does not
        // proceed. The pending record is put back while the lock is
        // still held; a rollback failure is combined with (never
        // replaces) this error and logged (LC-09).
        let primary = format!(
            "cannot clear the approval deadline for `{}`: {}",
            display_safe(name, false),
            display_safe(&rb, false)
        );
        return Err(match crate::registry::save_if_absent(root, &pending) {
            Ok(_) => primary,
            Err(e2) => combined_error(
                "approve rollback",
                "restore the pending record",
                &primary,
                &format!("failed: {}", display_safe(&e2, false)),
            ),
        });
    }
    // The launch is slow and takes the lock itself; it must not run under ours.
    drop(lock);
    match spawn(root, cfg, tmux, &request) {
        Ok(spawned) => Ok(spawned),
        Err(e) => {
            // Restore the pending record only into the free slot
            // (LC-04): a worker spawned under this name in the gap owns
            // it now, and overwriting it with the stale pending record
            // would lose the live worker. The deadline sidecar follows
            // the record: restoring it over a name a new worker owns
            // would rewrite that worker's deadline. Rollback failures
            // are logged and combined with the launch error, which
            // stays primary (LC-09).
            let mut primary = e;
            match crate::registry::save_if_absent(root, &pending) {
                Ok(true) => {
                    if let Err(rb) = set_approval_deadline(root, name, deadline) {
                        primary = combined_error(
                            "approve rollback",
                            "restore the approval deadline",
                            &primary,
                            &format!("failed: {}", display_safe(&rb, false)),
                        );
                    }
                }
                Ok(false) => {
                    primary = combined_error(
                        "approve rollback",
                        "restore the pending record",
                        &primary,
                        "skipped: a new record now owns the name",
                    );
                }
                Err(rb) => {
                    primary = combined_error(
                        "approve rollback",
                        "restore the pending record",
                        &primary,
                        &format!("failed: {}", display_safe(&rb, false)),
                    );
                }
            }
            Err(primary)
        }
    }
}

/// `mx worker deny NAME [REASON]`: refuse a pending worker. The record stays,
/// marked `denied`, because the interesting question after the fact is who
/// asked for what and why it was refused — not only what ran.
pub(crate) fn deny(root: &Path, name: &str, reason: &str) -> Result<Worker, String> {
    // Deny through a locked re-read, the same shape the approval sweep
    // uses: an approve landing between this snapshot and the write
    // must not be clobbered back to `denied` by a stale record,
    // and `update` re-checks the pending status under the lock.
    let snapshot = crate::registry::find(root, name)?
        .ok_or_else(|| format!("worker `{}` does not exist", display_safe(name, false)))?;
    if !can_transition(&snapshot.status, "denied", TransitionVia::Deny) {
        return Err(format!(
            "worker `{}` is `{}`; only a pending worker can be denied",
            display_safe(name, false),
            display_safe(snapshot.status_label(), false)
        ));
    }
    let updated = crate::registry::update(root, &snapshot, |live| {
        // `Deny` is a column of the matrix, not a second predicate: the
        // `pending -> denied` rule lives in `registry::can_transition`.
        if !can_transition(&live.status, "denied", TransitionVia::Deny) {
            return false;
        }
        live.status = "denied".into();
        live.updated = crate::util::now_secs();
        true
    })?;
    let Some(worker) = updated else {
        // The record moved between the snapshot and the locked write
        // (an approve, a second deny, a forget). Report the live
        // status when there is one, in the same refusal wording.
        return Err(match crate::registry::find(root, name)? {
            Some(current) => format!(
                "worker `{}` is `{}`; only a pending worker can be denied",
                display_safe(name, false),
                display_safe(current.status_label(), false)
            ),
            None => format!(
                "worker `{}` changed before it could be denied; left it alone",
                display_safe(name, false)
            ),
        });
    };
    if !reason.trim().is_empty() {
        let note = format!("denied: {}", reason.trim());
        crate::log::warning("approve", &note);
    }
    // The denial is already persisted; a deadline that cannot be
    // cleared must not turn a recorded refusal into a reported failure,
    // but it must not vanish either (LC-09).
    if let Err(e) = set_approval_deadline(root, name, None) {
        crate::log::warning(
            "approve deny",
            &format!(
                "worker `{}` is denied but its approval deadline could not be cleared: {}",
                display_safe(name, false),
                display_safe(&e, false)
            ),
        );
    }
    Ok(worker)
}

/// Where a pending request's deadline lives: a sidecar, not a record field.
///
/// The deadline only means anything while the request is pending, and keeping
/// it out of the record keeps the on-disk shape (and every `Worker` literal)
/// untouched. The file is one decimal u64, removed by approve and deny.
pub(crate) fn approval_file(root: &Path, name: &str) -> PathBuf {
    project_state_dir(root)
        .join("approvals")
        .join(sidecar_name(name))
}

/// One file name for one worker name. `check_name` refuses `..` and absolute
/// names, but the sidecar is the only name-keyed file that joins the raw name
/// instead of a hashed stem, and it is both written and deleted: one bad name
/// would be an arbitrary file write. Folding the separators keeps every name
/// inside `approvals/` even if validation ever loosens, and leaves the common
/// `fix/cli`-style name unchanged in the file system (`fix-cli`).
fn sidecar_name(name: &str) -> String {
    name.chars()
        .map(|c| if c == '/' || c == '\\' { '-' } else { c })
        .collect()
}

/// Write or clear one deadline sidecar, reporting failure to the caller
/// (LC-09). Clearing a sidecar that is already gone is success; every
/// other failure — a directory that cannot be created, a write that
/// fails, a file that cannot be removed — is an error the caller
/// combines with its primary outcome instead of dropping silently.
pub(crate) fn set_approval_deadline(
    root: &Path,
    name: &str,
    deadline: Option<u64>,
) -> Result<(), String> {
    // The deadline and the record are one fact: a request is pending until this
    // instant. Record writers hold the project registry lock, so the sidecar
    // takes the same lock — otherwise the sweep could expire a request by a
    // deadline another process had just replaced, leaving a pending worker with
    // no expiration, or an expired one still counted as pending (audit C3:
    // "split state, no shared lock"). The lock is reentrant per thread, so the
    // callers that already hold it (`spawn`, `approve`, `kill`) are unaffected.
    let _lock = crate::registry::lock(root)?;
    let path = approval_file(root, name);
    match deadline {
        Some(deadline) => {
            if let Some(dir) = path.parent() {
                crate::util::ensure_dir(dir).map_err(|e| {
                    format!(
                        "cannot create {}: {}",
                        display_safe(&dir.display().to_string(), false),
                        display_safe(&e.to_string(), false)
                    )
                })?;
            }
            crate::util::atomic_write(&path, &deadline.to_string()).map_err(|e| {
                format!(
                    "cannot write {}: {}",
                    display_safe(&path.display().to_string(), false),
                    display_safe(&e.to_string(), false)
                )
            })
        }
        None => match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!(
                "cannot remove {}: {}",
                display_safe(&path.display().to_string(), false),
                display_safe(&e.to_string(), false)
            )),
        },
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
pub(crate) fn sweep_approvals(root: &Path, cfg: &Config, workers: &mut [Worker]) -> Vec<String> {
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
            // Same rule, judged by the matrix's `Sweep` column.
            if !can_transition(&live.status, "denied", TransitionVia::Sweep) {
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
                if let Err(e) = set_approval_deadline(root, &worker.name, None) {
                    crate::log::warning(
                        "approve sweep deadline",
                        &format!(
                            "worker `{}` is denied but its approval deadline could not be cleared: {}",
                            display_safe(&worker.name, false),
                            display_safe(&e, false)
                        ),
                    );
                }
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
