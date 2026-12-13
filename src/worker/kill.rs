use crate::tmux::Tmux;
use super::{
    caller_identity, descendants_from, session_name, session_slug, set_approval_deadline,
    tmux_for, unknown_worker_error,
};
use crate::config::Config;
use crate::inbox::Cursor;
use crate::registry::{can_transition, TransitionVia, Worker, file_stem, read_record, workers_dir};
use crate::util::{display_safe, project_state_dir};
use std::collections::HashSet;
use std::path::Path;

/// The refusal for a self-kill, `hit` being the worker in the closing set
/// that is the caller itself (`hit == target`) or a descendant of the target
/// the caller runs inside.
fn self_kill_refusal(target: &str, hit: &str) -> String {
    let hint = "finish with `mx worker submit-result` and let your parent close \
                the session"
        .to_string();
    if hit == target {
        format!(
            "refusing to close `{}`: this process runs inside that worker's session, so it \\
             would die before reporting; {} (`mx worker kill {} --force` overrides)",
            display_safe(target, false),
            hint,
            display_safe(target, false),
        )
    } else {
        format!(
            "refusing to close `{}`: this worker (`{}`) is inside its subtree, so the kill would \\
             take this session with it; {} (`mx worker kill {} --force` overrides)",
            display_safe(target, false),
            display_safe(hit, false),
            hint,
            display_safe(target, false),
        )
    }
}

/// Why a plain kill `from -> killed` was refused, naming the legal exit
/// from `from` (SPEC-01 §4 Kill, D1/D2). The frozen matrix authorizes
/// only `running|waiting|done|error|paused -> killed`: `pending` leaves
/// by approve/deny/sweep and `denied` keeps its audit trace, so neither
/// may be *marked* `killed` - but removal is not a status write, so
/// `kill --forget` (alone, or after a deny) remains the explicit route.
fn kill_refusal(worker: &Worker) -> String {
    let name = display_safe(&worker.name, false);
    let hint = match &*worker.status {
        "pending" => format!(
            "only approve, deny or the approval sweep can move a pending worker; \
             deny it first (`mx worker deny {name}`) then `mx worker kill {name} --forget`, \
             or `mx worker kill {name} --forget` directly (deletion is not a status write)"
        ),
        "denied" => format!(
            "denied is absorbing and its record is the audit trail; \
             `mx worker kill {name} --forget` removes the record \
             (deletion is not a status write)"
        ),
        other if !crate::registry::KNOWN_STATUSES.contains(&other) => format!(
            "this record's status `{}` is not in the status vocabulary, so no \
             transition can move it; fix the record on disk, or \
             `mx worker kill {name} --forget` removes it (deletion is not a \
             status write)",
            display_safe(other, false)
        ),
        _ => format!(
            "only a running, waiting, done, error or paused worker can be \
             marked killed; `mx worker kill {name} --forget` removes the \
             record instead (deletion is not a status write)"
        ),
    };
    format!(
        "refusing to kill `{name}`: status transition `{} -> killed` via Kill \
         is refused by SPEC-01; {hint}",
        display_safe(&worker.status, false),
    )
}

/// Refuse a kill that would close the session this process runs in.
///
/// A worker that closes its own session - or an ancestor's, which takes the
/// whole subtree with it - dies before it can report, so the parent waits out
/// its timeout and gets no result at all. The caller comes from
/// [`caller_identity`], so unsetting `MX_WORKER` does not turn the guard off.
/// `force` is the explicit override, for a caller that really means it.
pub(crate) fn check_self_kill(
    root: &Path,
    subtree: &[Worker],
    target: &str,
    force: bool,
) -> Result<(), String> {
    if force {
        return Ok(());
    }
    let Some(caller) = caller_identity(root) else {
        return Ok(());
    };
    let Some(hit) = subtree.iter().find(|w| w.name.as_ref() == caller) else {
        return Ok(());
    };
    Err(self_kill_refusal(target, &hit.name))
}

/// [`check_self_kill`] for the forget path whose target has no record in the
/// listing (LC-08): the caller may still *be* the target by name, or run
/// inside a descendant that does have a record. Without this arm a worker
/// whose record was deleted could close its own derived session and die
/// before reporting, exactly what the guard exists to prevent.
fn check_self_kill_without_record(
    root: &Path,
    all: &[Worker],
    target: &str,
    force: bool,
) -> Result<(), String> {
    if force {
        return Ok(());
    }
    let Some(caller) = caller_identity(root) else {
        return Ok(());
    };
    if caller == target {
        return Err(self_kill_refusal(target, target));
    }
    if descendants_from(all, target)
        .iter()
        .any(|w| &*w.name == caller.as_str())
    {
        return Err(self_kill_refusal(target, &caller));
    }
    Ok(())
}

/// Close a worker's session, and its whole subtree with it.
///
/// `force` overrides [`check_self_kill`]: a caller running inside the target's
/// session (or inside one of its descendants) is refused by default.
///
/// The registry is re-listed under the lock here (LC-06): a snapshot taken
/// before the lock -- a concurrent spawn, restart or status change -- must
/// never decide which session is closed or which record is removed. There is
/// deliberately no list-passing variant any more; prune revalidates through
/// [`kill_for_prune`] instead. The lock covers the read-check-judge and the
/// record writes, not the `tmux kill-session` forks: the sessions close in
/// the unlocked window between them, and every write re-validates the
/// incarnation it was judged on, so a concurrent spawn/restart is seen,
/// never clobbered.
///
/// A plain kill (no `--forget`) is a status *write*, so SPEC-01 §4 judges
/// it by [`can_transition`] with [`TransitionVia::Kill`] on that fresh
/// listing: only `running|waiting|done|error|paused -> killed` passes.
/// The whole subtree is judged before any session closes, so a refusal
/// (`pending`, `denied`, `exited` or an unknown status anywhere in the
/// subtree) leaves every session, record, status channel and approval
/// deadline intact and names the legal exit instead. An already-`killed`
/// member is the caller's no-op (SPEC-01 §4): its session is rechecked
/// and its channel/deadline cleared, but no record is rewritten.
/// `--forget` never judges a transition: deletion is not a status write
/// (SPEC-01 §2), which is the documented `pending` route - deny then
/// forget, or forget directly - and prune's route too.
pub(crate) fn kill(
    root: &Path,
    tmux: &Tmux,
    name: &str,
    forget: bool,
    force: bool,
) -> Result<(), String> {
    kill_impl(root, tmux, name, forget, force)
}

fn kill_impl(
    root: &Path,
    tmux: &Tmux,
    name: &str,
    forget: bool,
    force: bool,
) -> Result<(), String> {
    // The read-check-write sequence must be atomic with respect to a spawn of
    // the same name (and with respect to another kill or status change).
    let _lock = crate::registry::lock(root)?;
    // One fresh snapshot, taken under the lock, for both the target lookup
    // and the descendant walk (LC-06): a descendant spawned after any
    // caller-side snapshot is seen, and a target restarted since is closed
    // as the record it now is, not as the snapshot remembered it.
    let all = crate::registry::list(root)?;
    let target = match all.iter().find(|w| &*w.name == name).cloned() {
        Some(worker) => worker,
        // A crash can leave a tmux session without a record. `--forget`
        // closes the session name spawn would have derived on this server,
        // but only when there is genuinely no record file: a corrupt one is
        // an error propagated *before* any removal (LC-08), so the session
        // is never orphaned behind a lying `Ok` the operator cannot retry.
        None if forget => {
            if let Some(err) = corrupt_record_error(root, name) {
                return Err(err);
            }
            check_self_kill_without_record(root, &all, name, force)?;
            let session = {
                let cfg = Config::load(root).map_err(|e| {
                    format!(
                        "cannot derive the session for `{}` without a readable config: {}",
                        display_safe(name, false),
                        display_safe(&e, false)
                    )
                })?;
                session_name(&cfg, &session_slug(name.trim(), 36))
            };
            match tmux.session_state(&session) {
                Ok(true) => tmux.kill_session(&session).map_err(|e| {
                    format!(
                        "cannot close derived tmux session `{}`: {}",
                        display_safe(&session, false),
                        display_safe(&e, false)
                    )
                })?,
                Ok(false) => {}
                Err(e) => {
                    return Err(format!(
                        "cannot check derived tmux session `{}`: {}",
                        display_safe(&session, false),
                        display_safe(&e, false)
                    ))
                }
            }
            remove_status_channel(root, name, true)?;
            // No record means no recorded worker directory: the project root
            // is the one directory mx can still assume (a worker spawned
            // without `--dir`). The outbox there is kept by policy, so the
            // cursor is moved to its EOF rather than dropped -- removing it let
            // a same-name successor replay the predecessor's result lines. With
            // no outbox at that path, or one mx cannot vouch for, the cursors
            // are dropped exactly as before (best effort: a forget with no
            // record must still complete).
            Cursor::seed_or_drop_cursors(root, name, root);
            // The name-keyed channel state and the per-worker files an older mx
            // wrote (the Codex trust profile, the Claude MCP json) are still
            // purged by their derived names -- each is a no-op when absent and
            // none touches the user's shared config (LC-07/LC-10 limits).
            crate::messages::forget(root, name)?;
            crate::harness::builtins::codex::purge_codex_profile(root, name)?;
            crate::harness::builtins::claude::purge_claude_mcp_config(root, name)?;
            set_approval_deadline(root, name, None)?;
            crate::registry::remove(root, name)?;
            return Ok(());
        }
        None => return Err(unknown_worker_error(name)),
    };
    // Children are separate tmux sessions and separate records. Closing a
    // parent without them would leave orphans that keep running and keep
    // reporting to a worker that no longer exists.
    let mut subtree = descendants_from(&all, name);
    subtree.push(target);
    check_self_kill(root, &subtree, name, force)?;
    // SPEC-01 §4 (Kill): judge every status write of a plain kill up
    // front, on the listing just re-read under the lock. Refusing here -
    // before the first session closes - keeps a refusal atomic: nothing
    // is closed, written or cleared. `--forget` skips the helper entirely
    // (deletion, §2). An already-`killed` member is exempted as a
    // no-op below, never as a `killed -> killed` write.
    if !forget {
        for worker in &subtree {
            if &*worker.status != "killed"
                && !can_transition(&worker.status, "killed", TransitionVia::Kill)
            {
                return Err(kill_refusal(worker));
            }
        }
    }
    // The registry lock guards the read-check-write, not the tmux forks:
    // closing each session forks `tmux kill-session` and can queue every
    // other registry writer behind the slowest kill. The lock is dropped
    // for the closes and retaken for the writes; every record write
    // re-validates the incarnation it was judged on, so a concurrent
    // spawn/restart in the unlocked window is seen, never clobbered.
    drop(_lock);
    for worker in &subtree {
        close_worker_session(worker)?;
    }
    let _lock = crate::registry::lock(root)?;
    for worker in subtree {
        // A status report that raced the kill must not resurrect a live
        // status on the next refresh. On the forget path a channel that
        // cannot be removed is an error (it would otherwise merge into a
        // same-name successor); a plain kill keeps the record, so a stuck
        // channel is logged and the kill still lands on the record.
        remove_status_channel(root, &worker.name, forget)?;
        if forget {
            // A concurrent forget of the same member may have removed the
            // record in the unlocked window; a gone record is the other
            // killer's done work, and `remove` on a missing name would
            // error, so re-check before the purge.
            if crate::registry::find(root, &worker.name)?.is_some() {
                forget_worker(root, &worker)?;
            }
        } else {
            // The session is closed; the record write re-validates the
            // identity under the lock: a concurrent kill/forget that
            // already removed the record, or a same-name successor that
            // respawned in the unlocked window, must not be clobbered
            // with `killed` from this stale snapshot. A gone record is
            // the other killer's done work, not this call's failure; a
            // successor is left exactly as it is.
            let live = crate::registry::find(root, &worker.name)?;
            if live.is_none_or(|current| current.same_incarnation(&worker)) {
                let mut worker = worker;
                // Pre-validated above the loop under this same lock. A member
                // already `killed` reaches here as a no-op: no status write
                // and no save (the session close and channel removal above
                // still ran); every other member writes `killed` exactly once.
                if &*worker.status != "killed" {
                    worker.status = "killed".into();
                    worker.updated = crate::util::now_secs();
                    crate::registry::save(root, &worker)?;
                }
                // The approval deadline only means anything while pending; a
                // killed record must not leave one for a later incarnation to
                // be swept by (LC-08). The kill has landed (session closed,
                // and the record saved unless it was already `killed`), so a
                // failed clear is logged — like the
                // status channel above — instead of aborting the rest of the
                // subtree, but it must not vanish either (LC-09).
                if let Err(e) = set_approval_deadline(root, &worker.name, None) {
                    crate::log::warning(
                        "kill",
                        &format!(
                            "worker `{}` is killed but its approval deadline could not be cleared: {}",
                            display_safe(&worker.name, false),
                            display_safe(&e, false)
                        ),
                    );
                }
            }
        }
    }
    Ok(())
}

/// Close one worker's tmux session through its own socket handle.
fn close_worker_session(worker: &Worker) -> Result<(), String> {
    let handle = tmux_for(worker);
    match handle.session_state(&worker.session) {
        Ok(true) => handle.kill_session(&worker.session),
        Ok(false) => Ok(()),
        Err(e) => Err(format!(
            "cannot check tmux session `{}`: {}",
            display_safe(&worker.session, false),
            display_safe(&e, false)
        )),
    }
}

/// Remove the per-worker status channel file. See the caller for why a
/// forget propagates a removal failure while a plain kill only logs it.
fn remove_status_channel(root: &Path, name: &str, forget: bool) -> Result<(), String> {
    let path = crate::registry::status_channel(root, name);
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) if forget => Err(format!(
            "cannot remove {}: {}",
            display_safe(&path.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )),
        Err(e) => {
            crate::log::warning(
                "kill",
                &format!(
                    "cannot remove status channel {}: {}",
                    display_safe(&path.display().to_string(), false),
                    display_safe(&e.to_string(), false)
                ),
            );
            Ok(())
        }
    }
}

/// The forget half of a kill, for one worker whose session is already
/// closed and whose status channel is already removed. The caller holds
/// the registry lock.
///
/// Order is retry-shaped: the incarnation bound (cursor seeded at the
/// outbox EOF, LC-07) and the per-worker file purge (LC-10) run *before*
/// the record is removed,
/// so a failure there propagates with the record still present to retry
/// from instead of stranding a live session behind a removed record.
fn forget_worker(root: &Path, worker: &Worker) -> Result<(), String> {
    Cursor::forget_incarnation(root, worker)?;
    purge_per_worker_files(root, worker)?;
    // No record survives to be pending again, and a same-name successor
    // must not inherit this incarnation's approval deadline (LC-08).
    // Cleared before the record is removed so a failure propagates with
    // the record still present to retry from (LC-09).
    set_approval_deadline(root, &worker.name, None)?;
    // The message-log purge runs *before* the record goes, like every other step
    // above: `messages::forget` can fail (an `EISDIR` or `EPERM` log), and a
    // failure after the record was removed left files no listing would ever name
    // again, so nothing could retry the purge. This is the order the
    // record-absent purge below already uses.
    crate::messages::forget(root, &worker.name)?;
    crate::registry::remove(root, &worker.name)?;
    // Keep the transcript on a plain kill so restart can resume it, but a
    // forgotten worker must not leak a conversation into a future worker that
    // reuses the worker (and session) name. The driver owns the directory, so
    // every harness that isolates one is covered by the same rule instead of a
    // special case per name. A failure here is reported, not swallowed: the
    // record is already gone, so a silent survivor would never be mentioned
    // again.
    if let Some(dir) = crate::harness::from_name(&worker.harness)
        .session_state_dir(root, &worker.session)
    {
        if let Err(e) = std::fs::remove_dir_all(&dir) {
            if e.kind() != std::io::ErrorKind::NotFound {
                return Err(format!(
                    "worker forgotten, but cannot remove the transcript {}: {}",
                    display_safe(&dir.display().to_string(), false),
                    display_safe(&e.to_string(), false)
                ));
            }
        }
    }
    Ok(())
}

/// Purge exactly the per-worker files mx created for this one worker
/// (LC-10): the Codex trust profile layer and the Claude MCP json an older mx
/// wrote, each derived from worker + root. The user's shared
/// `~/.codex/config.toml` and project `.mcp.json` are never named here, let
/// alone removed.
fn purge_per_worker_files(root: &Path, worker: &Worker) -> Result<(), String> {
    // The driver whose files they are removes them: the same shape as the
    // session-directory purge next to it. Comparing names here put a second
    // spelling of every harness in `worker/`, next to the hook that already
    // existed for directories.
    crate::harness::from_name(&worker.harness).purge_per_worker(root, &worker.name)
}

/// Why a record that is absent from the listing must still block a forget:
/// its canonical file exists but does not parse (LC-08). `None` means there
/// is no such file in either the current or the legacy workers directory,
/// i.e. the record really is missing and the derived-session cleanup may
/// proceed. A file that parses but names a different worker is refusal
/// material too: removing it by stem would delete somebody else's record.
fn corrupt_record_error(root: &Path, name: &str) -> Option<String> {
    let file = format!("{}.json", file_stem(name));
    for dir in [workers_dir(root), project_state_dir(root).join("agents")] {
        let path = dir.join(&file);
        if std::fs::symlink_metadata(&path).is_err() {
            continue;
        }
        return Some(match read_record(&path) {
            Ok(parsed) if &*parsed.name == name => {
                // Parseable and ours, yet absent from the listing (a
                // duplicate superseded in the list pass): not corrupt, and
                // `registry::remove` below resolves it by content.
                return None;
            }
            Ok(parsed) => format!(
                "record file {} names worker `{}` instead of `{}`; refusing to forget \
                 either until it is fixed by hand",
                display_safe(&path.display().to_string(), false),
                display_safe(&parsed.name, false),
                display_safe(name, false),
            ),
            Err(e) => format!(
                "worker record for `{}` is corrupt or unreadable ({}: {}); refusing to \
                 forget it -- fix or remove the record by hand (its tmux session was \
                 left untouched)",
                display_safe(name, false),
                display_safe(&path.display().to_string(), false),
                display_safe(&e, false),
            ),
        });
    }
    None
}

/// What one prune step actually did, so `mx worker prune` counts and
/// reports only real effects (LC-06).
#[derive(Debug, Default)]
pub(crate) struct PruneOutcome {
    /// The target record was removed by this call.
    pub removed: bool,
    /// Why the target was left alone (no longer eligible, or already
    /// gone); `None` exactly when `removed` is true.
    pub skip_reason: Option<String>,
    /// Descendants left running by this prune -- `(name, status)` for every
    /// descendant that is not itself in the prune's selected set. They are
    /// excluded, never cascaded over silently.
    pub excluded_descendants: Vec<(String, String)>,
}

/// Prune one worker: forget it only if, re-listed fresh under the lock, it
/// still matches the prune scope (`want_done`/`want_failed` statuses and the
/// optional direct-parent scope). Descendants are *not* cascaded: one that
/// is itself selected is pruned by its own step, and any other descendant
/// is reported in [`PruneOutcome::excluded_descendants`] and left alive.
///
/// Prune is deletion (`--forget`), not a `Kill` status write, so no
/// `can_transition` is judged here (SPEC-01 §2): the revalidated
/// `done|error` selection above is the only gate, exactly as a direct
/// `kill --forget` of one of those records needs none.
pub(crate) fn kill_for_prune(
    root: &Path,
    // Kept for symmetry with `kill`: the session handle is resolved from
    // the record's own socket (`tmux_for`), never the caller's, exactly as
    // the cascade path has always done.
    _tmux: &Tmux,
    name: &str,
    want_done: bool,
    want_failed: bool,
    parent: Option<&str>,
    selected: &HashSet<String>,
) -> Result<PruneOutcome, String> {
    let _lock = crate::registry::lock(root)?;
    let all = crate::registry::list(root)?;
    let Some(target) = all.iter().find(|w| &*w.name == name).cloned() else {
        return Ok(PruneOutcome {
            removed: false,
            skip_reason: Some("already gone".to_string()),
            excluded_descendants: Vec::new(),
        });
    };
    let status_ok = (want_done && &*target.status == "done")
        || (want_failed && &*target.status == "error");
    let scope_ok = parent.is_none_or(|p| &*target.parent == p);
    if !status_ok || !scope_ok {
        return Ok(PruneOutcome {
            removed: false,
            skip_reason: Some(format!(
                "no longer eligible (status {}, parent {})",
                display_safe(&target.status, false),
                if target.parent.is_empty() {
                    "(root)".to_string()
                } else {
                    display_safe(&target.parent, false)
                }
            )),
            excluded_descendants: Vec::new(),
        });
    }
    let excluded_descendants = descendants_from(&all, name)
        .iter()
        .filter(|d| !selected.contains(&*d.name))
        .map(|d| (d.name.to_string(), d.status.to_string()))
        .collect();
    // Only the target's own session closes in a prune step, so only the
    // target itself is self-kill material here.
    check_self_kill(root, std::slice::from_ref(&target), name, false)?;
    close_worker_session(&target)?;
    remove_status_channel(root, name, true)?;
    forget_worker(root, &target)?;
    Ok(PruneOutcome {
        removed: true,
        skip_reason: None,
        excluded_descendants,
    })
}
