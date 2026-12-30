use super::{
    caller_identity, descendants_from, is_child, is_descendant, session_name, session_slug,
    set_approval_deadline, tmux_for, unknown_worker_error,
};
use crate::config::Config;
use crate::inbox::Cursor;
use crate::registry::{can_transition, file_stem, read_record, workers_dir, TransitionVia, Worker};
use crate::tmux::Tmux;
use crate::util::{display_safe, project_state_dir};
use std::collections::HashSet;
use std::path::Path;

/// How often one kill looks again for workers spawned under the target while
/// it was closing sessions. Past that, something keeps spawning them.
const MAX_CLOSE_ROUNDS: usize = 5;

fn self_kill_refusal(target: &str) -> String {
    let target = display_safe(target, false);
    format!(
        "refusing to close `{target}`: this process runs inside that worker's session, so it \
         would die before reporting; finish with `mx worker submit-result` and let your parent \
         close the session (`mx worker kill {target} --force` overrides)"
    )
}

/// The refusal for a worker that asks to close a worker outside its subtree.
fn foreign_kill_refusal(all: &[Worker], caller: &str, target: &str) -> String {
    let refused = format!("refusing to close `{}`", display_safe(target, false));
    let shown = display_safe(caller, false);
    match all.iter().find(|w| &*w.name == caller) {
        Some(record) => {
            let parent = if record.parent.is_empty() {
                "the orchestrator".to_string()
            } else {
                format!("your parent `{}`", display_safe(&record.parent, false))
            };
            format!(
                "{refused}: worker `{shown}` may only close its own descendants, with or without \
                 --force; ask {parent} to close it, or finish with `mx worker submit-result`"
            )
        }
        None => format!(
            "{refused}: `{shown}` is a worker without a record in this project, so it may not \
             close any worker here, with or without --force; ask the orchestrator to close it"
        ),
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

/// Refuse a kill the caller has no right to, on a fresh listing.
///
/// `caller` is [`caller_identity`], so unsetting `MX_WORKER` does not lift the
/// rule. `None` is the user, the orchestrator or their dashboard: they may close
/// anything. A worker may close its own descendants and nobody else, and `force`
/// does not change that. What `force` does allow is closing the caller's own
/// session, which is refused by default: the worker would die before it can
/// report, and its parent would wait out the timeout with no result.
/// [`check_restart_rights`] is the same rule for a restart.
fn check_kill_rights(
    caller: Option<&str>,
    all: &[Worker],
    target: &str,
    force: bool,
) -> Result<(), String> {
    let Some(caller) = caller else {
        return Ok(());
    };
    if caller == target && all.iter().any(|w| &*w.name == caller) {
        return if force {
            Ok(())
        } else {
            Err(self_kill_refusal(target))
        };
    }
    if is_descendant(all, caller, target) {
        return Ok(());
    }
    Err(foreign_kill_refusal(all, caller, target))
}

/// Refuse a restart the caller has no right to, on a fresh listing. A restart
/// closes the session too, so the rule is that of [`check_kill_rights`], less
/// the override: restarting the session this process runs in ends this process
/// before it can start the worker again.
pub(crate) fn check_restart_rights(
    caller: Option<&str>,
    all: &[Worker],
    target: &str,
) -> Result<(), String> {
    let Some(caller) = caller.filter(|caller| !is_descendant(all, caller, target)) else {
        return Ok(());
    };
    let refused = format!("refusing to restart `{}`", display_safe(target, false));
    if caller == target {
        return Err(format!(
            "{refused}: this process runs inside that worker's session, so it would die before \
             starting it again; ask your parent or the orchestrator to restart it"
        ));
    }
    Err(format!(
        "{refused}: worker `{}` may only restart its own descendants; ask your parent or the \
         orchestrator to restart it",
        display_safe(caller, false)
    ))
}

/// Close a worker's session, and its whole subtree with it.
///
/// Who may close what, and what `force` changes, is [`check_kill_rights`].
///
/// The registry is re-listed under the lock here (LC-06): a snapshot taken
/// before the lock -- a concurrent spawn, restart or status change -- must
/// never decide which session is closed or which record is removed. There is
/// deliberately no list-passing variant any more; prune revalidates through
/// [`kill_for_prune`] instead. The lock covers the read-check-judge and each
/// record write, not the `tmux kill-session` forks: the sessions close in
/// the unlocked window between them, and every write re-validates the
/// incarnation it was judged on (see [`settle_closed`]), so a concurrent
/// spawn/restart is seen, never clobbered.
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
    // Asks every tmux server, so before the lock.
    let caller = caller_identity(root);
    // The read-check-write sequence must be atomic with respect to a spawn of
    // the same name (and with respect to another kill or status change).
    let lock = crate::registry::lock(root)?;
    // One fresh snapshot, taken under the lock, for both the target lookup
    // and the descendant walk (LC-06): a descendant spawned after any
    // caller-side snapshot is seen, and a target restarted since is closed
    // as the record it now is, not as the snapshot remembered it.
    let all = crate::registry::list(root)?;
    let target = match all.iter().find(|w| &*w.name == name).cloned() {
        Some(worker) => worker,
        None if forget => {
            // A corrupt record file is an error propagated *before* any
            // removal (LC-08), so the session is never orphaned behind a
            // lying `Ok` the operator cannot retry.
            if let Some(err) = corrupt_record_error(root, name) {
                return Err(err);
            }
            check_kill_rights(caller.as_deref(), &all, name, force)?;
            return forget_without_record(root, tmux, name);
        }
        None => return Err(unknown_worker_error(name)),
    };
    check_kill_rights(caller.as_deref(), &all, name, force)?;
    // Children are separate tmux sessions and separate records. Closing a
    // parent without them would leave orphans that keep running and keep
    // reporting to a worker that no longer exists.
    let mut closing = descendants_from(&all, name);
    closing.push(target.clone());
    // SPEC-01 §4 (Kill): judge every status write of a plain kill up
    // front, on the listing just re-read under the lock. Refusing here -
    // before the first session closes - keeps a refusal atomic: nothing
    // is closed, written or cleared.
    if !forget {
        if let Some(refused) = closing.iter().find(|w| !may_mark_killed(w)) {
            return Err(kill_refusal(refused));
        }
    }
    // Closing a session forks `tmux kill-session`; under the lock that would
    // queue every other registry writer behind the slowest one.
    drop(lock);
    let (closed, mut left) = close_sessions(root, &target, closing, forget)?;
    for worker in &closed {
        if !settle_closed(root, worker, forget)? {
            left.push(worker.name.to_string());
        }
    }
    if left.is_empty() {
        return Ok(());
    }
    Err(format!(
        "spawned or restarted while `{}` was being closed, and left alone: {}; close them by \
         name",
        display_safe(name, false),
        left.iter()
            .map(|n| format!("`{}`", display_safe(n, false)))
            .collect::<Vec<_>>()
            .join(", ")
    ))
}

/// Forget a worker that has no record file, under the caller's registry lock.
///
/// A crash can leave a tmux session without a record. `--forget`
/// closes the session name spawn would have derived on this server,
/// but only when there is genuinely no record file: the caller has checked.
fn forget_without_record(root: &Path, tmux: &Tmux, name: &str) -> Result<(), String> {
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
    // Nothing says which harness it ran, so ask each of them.
    for harness in crate::harness::builtins::BUILTINS {
        remove_transcript(harness, root, &session)?;
    }
    crate::registry::remove(root, name)
}

/// Close the sessions of `closing`, the subtree of `target`, then those of the
/// workers that joined it meanwhile. Called without the registry lock.
///
/// Returns the workers whose session was closed, deepest first, so that a
/// failure to settle one leaves the records above it to retry from, and the
/// names of the late ones that were left alone.
fn close_sessions(
    root: &Path,
    target: &Worker,
    mut closing: Vec<Worker>,
    forget: bool,
) -> Result<(Vec<Worker>, Vec<String>), String> {
    let mut closed: Vec<Worker> = Vec::new();
    let mut left: Vec<String> = Vec::new();
    for round in 1.. {
        for worker in &closing {
            close_worker_session(worker)?;
        }
        closed.retain(|old| closing.iter().all(|new| new.name != old.name));
        closing.append(&mut closed);
        closed = closing;
        // A worker of the subtree may have spawned or restarted another one
        // before its own session was closed. Once the target's record is gone
        // or belongs to a successor, what hangs below that name is not ours.
        let all = crate::registry::list(root)?;
        if !all
            .iter()
            .any(|w| w.name == target.name && w.same_incarnation(target))
        {
            break;
        }
        let (late, refused): (Vec<Worker>, Vec<Worker>) = descendants_from(&all, &target.name)
            .into_iter()
            .filter(|w| {
                !closed
                    .iter()
                    .any(|c| c.name == w.name && c.same_incarnation(w))
            })
            .partition(|w| forget || may_mark_killed(w));
        if late.is_empty() || round == MAX_CLOSE_ROUNDS {
            left.extend(late.iter().chain(&refused).map(|w| w.name.to_string()));
            break;
        }
        closing = late;
    }
    Ok((closed, left))
}

/// Whether a plain kill may write `killed` on this record. One that already
/// says so is a no-op, never a `killed -> killed` write.
fn may_mark_killed(worker: &Worker) -> bool {
    &*worker.status == "killed" || can_transition(&worker.status, "killed", TransitionVia::Kill)
}

/// Write the outcome of a kill for one worker whose session was just closed.
///
/// The lock is taken per worker, so that a large subtree does not hold every
/// other command back until its last record. `Ok(false)` means that the name now
/// belongs to a successor, which is left exactly as it is. A record that is gone
/// is another killer's done work: nothing is left to do, and it must not come
/// back as `killed`.
fn settle_closed(root: &Path, worker: &Worker, forget: bool) -> Result<bool, String> {
    let _lock = crate::registry::lock(root)?;
    let Some(mut live) = crate::registry::find(root, &worker.name)? else {
        return Ok(true);
    };
    if !live.same_incarnation(worker) {
        return Ok(false);
    }
    // Approve and restore start a session under the same incarnation. A record
    // that moved since the close may have one again.
    if crate::registry::to_json(&live) != crate::registry::to_json(worker) {
        close_worker_session(&live)?;
    }
    // A status report that raced the kill must not resurrect a live
    // status on the next refresh. On the forget path a channel that
    // cannot be removed is an error (it would otherwise merge into a
    // same-name successor); a plain kill keeps the record, so a stuck
    // channel is logged and the kill still lands on the record.
    remove_status_channel(root, &live.name, forget)?;
    if forget {
        forget_worker(root, &live)?;
        return Ok(true);
    }
    if !may_mark_killed(&live) {
        return Err(kill_refusal(&live));
    }
    if &*live.status != "killed" {
        live.status = "killed".into();
        live.updated = crate::util::now_secs();
        crate::registry::save(root, &live)?;
    }
    // The approval deadline only means anything while pending; a killed
    // record must not leave one for a later incarnation to be swept by
    // (LC-08). The kill has landed, so a failed clear is logged — like the
    // status channel above — instead of aborting the rest of the subtree,
    // but it must not vanish either (LC-09).
    if let Err(e) = set_approval_deadline(root, &live.name, None) {
        crate::log::warning(
            "kill",
            &format!(
                "worker `{}` is killed but its approval deadline could not be cleared: {}",
                display_safe(&live.name, false),
                display_safe(&e, false)
            ),
        );
    }
    Ok(true)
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
    // A plain kill keeps the transcript so restart can resume it, but a
    // forgotten worker must not leak a conversation into a future worker that
    // reuses the worker (and session) name. Before the record goes, like the
    // rest: the record is what a retry finds the directory by.
    let harness = crate::harness::from_name(&worker.harness);
    remove_transcript(harness, root, &worker.session)?;
    crate::registry::remove(root, &worker.name)
}

/// Remove the conversation directory `harness` keeps for one session, if it
/// isolates one. The driver owns the directory, so every harness that has one is
/// covered by the same rule instead of a special case per name.
fn remove_transcript(
    harness: &crate::harness::builtins::Builtin,
    root: &Path,
    session: &str,
) -> Result<(), String> {
    let Some(dir) = harness.session_state_dir(root, session) else {
        return Ok(());
    };
    match std::fs::remove_dir_all(&dir) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!(
            "cannot remove the transcript {}: {}; fix that and forget the worker again",
            display_safe(&dir.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )),
        _ => Ok(()),
    }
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

/// Why prune leaves an eligible worker alone: mx read its `error` off the
/// screen, nobody reported it, and the harness may still get over it. A tmux
/// that does not answer is left to the kill, which fails on it.
pub(crate) fn prune_refusal(worker: &Worker) -> Option<String> {
    (worker.error_is_inferred() && tmux_for(worker).locate_pane(&worker.session).is_ok()).then(
        || {
            format!(
                "its error was only read off its screen and its session still runs; look at it, or close it with `mx worker kill {} --forget`",
                display_safe(&worker.name, false)
            )
        },
    )
}

/// Prune one worker: forget it only if, re-listed fresh under the lock, it
/// still matches the prune scope (`want_done`/`want_failed` statuses and the
/// optional direct-parent scope) and `caller`, when it is a worker, is one of
/// its ancestors. Descendants are *not* cascaded: one that
/// is itself selected is pruned by its own step, and any other descendant
/// is reported in [`PruneOutcome::excluded_descendants`] and left alive.
///
/// Prune is deletion (`--forget`), not a `Kill` status write, so no
/// `can_transition` is judged here (SPEC-01 §2): the revalidated
/// `done|error` selection above is the only gate, exactly as a direct
/// `kill --forget` of one of those records needs none.
pub(crate) fn kill_for_prune(
    root: &Path,
    caller: Option<&str>,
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
    let status_ok =
        (want_done && &*target.status == "done") || (want_failed && &*target.status == "error");
    let scope_ok = parent.is_none_or(|p| is_child(&all, &target, p));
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
    if caller.is_some_and(|c| !is_descendant(&all, c, name)) {
        return Ok(PruneOutcome {
            removed: false,
            skip_reason: Some("not a descendant of the calling worker".to_string()),
            excluded_descendants: Vec::new(),
        });
    }
    if let Some(why) = prune_refusal(&target) {
        return Ok(PruneOutcome {
            removed: false,
            skip_reason: Some(why),
            excluded_descendants: Vec::new(),
        });
    }
    let excluded_descendants = descendants_from(&all, name)
        .iter()
        .filter(|d| !selected.contains(&*d.name))
        .map(|d| (d.name.to_string(), d.status.to_string()))
        .collect();
    close_worker_session(&target)?;
    remove_status_channel(root, name, true)?;
    forget_worker(root, &target)?;
    Ok(PruneOutcome {
        removed: true,
        skip_reason: None,
        excluded_descendants,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::{find, remove, sample, save};

    /// What a concurrent forget or respawn left under the name while the
    /// sessions were closing is not this kill's to write.
    #[test]
    fn a_kill_neither_revives_a_forgotten_worker_nor_touches_a_successor() {
        let root = crate::util::TempRoot::new("kill-settle");
        let mut judged = sample("w", 1);
        judged.incarnation = "first".into();
        for forget in [false, true] {
            save(&root, &judged).unwrap();
            remove(&root, "w").unwrap();
            assert!(settle_closed(&root, &judged, forget).unwrap());
            assert!(find(&root, "w").unwrap().is_none());

            let mut successor = judged.clone();
            successor.incarnation = "second".into();
            save(&root, &successor).unwrap();
            let channel = crate::registry::status_channel(&root, "w");
            std::fs::create_dir_all(channel.parent().unwrap()).unwrap();
            std::fs::write(&channel, "done").unwrap();
            assert!(!settle_closed(&root, &judged, forget).unwrap());
            let live = find(&root, "w").unwrap().expect("the successor's record");
            assert_eq!(live.status, successor.status);
            assert!(channel.exists());
            std::fs::remove_file(&channel).unwrap();
        }
    }
}
