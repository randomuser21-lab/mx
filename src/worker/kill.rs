use crate::config::Config;
use crate::registry::Worker;
use crate::util::display_safe;
use std::path::Path;
use super::*;

/// Refuse a kill that would close the session this process runs in.
///
/// A worker that closes its own session - or an ancestor's, which takes the
/// whole subtree with it - dies before it can report, so the parent waits out
/// its timeout and gets no result at all. The caller comes from
/// [`caller_identity`], so unsetting MX_WORKER does not turn the guard off.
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
    let hint = "finish with `mx worker submit-result` or `mx worker status done` and let \
                your parent close the session"
        .to_string();
    if hit.name.as_ref() == target {
        return Err(format!(
            "refusing to close `{}`: this process runs inside that worker's session, so it \\
             would die before reporting; {} (`mx worker kill {} --force` overrides)",
            display_safe(target, false),
            hint,
            display_safe(target, false),
        ));
    }
    Err(format!(
        "refusing to close `{}`: this worker (`{}`) is inside its subtree, so the kill would \\
         take this session with it; {} (`mx worker kill {} --force` overrides)",
        display_safe(target, false),
        display_safe(&hit.name, false),
        hint,
        display_safe(target, false),
    ))
}

/// Close a worker's session, and its whole subtree with it.
///
/// `force` overrides [`check_self_kill`]: a caller running inside the target's
/// session (or inside one of its descendants) is refused by default.
///
/// `all` is a pre-parsed registry snapshot for a caller that already holds one
/// (a prune walking many workers); `None` reads the registry once here. Both
/// paths share [`kill_impl`], so a Prime/forget fix lands in one place.
pub fn kill(
    root: &Path,
    tmux: &dyn crate::backend::Backend,
    name: &str,
    forget: bool,
    force: bool,
) -> Result<(), String> {
    kill_impl(root, tmux, name, forget, force, None)
}

pub fn kill_with_list(
    all: &[Worker],
    root: &Path,
    tmux: &dyn crate::backend::Backend,
    name: &str,
    forget: bool,
    force: bool,
) -> Result<(), String> {
    kill_impl(root, tmux, name, forget, force, Some(all))
}

pub(crate) fn kill_impl(
    root: &Path,
    tmux: &dyn crate::backend::Backend,
    name: &str,
    forget: bool,
    force: bool,
    all: Option<&[Worker]>,
) -> Result<(), String> {
    // The read-check-write sequence must be atomic with respect to a spawn of
    // the same name (and with respect to another kill or status change).
    let _lock = crate::registry::lock(root)?;
    // One snapshot for both the target lookup and the descendant walk: a caller
    // that already parsed the registry (prune) passes it in, otherwise read it
    // once here instead of once per phase.
    let owned;
    let all: &[Worker] = match all {
        Some(slice) => slice,
        None => {
            owned = crate::registry::list(root)?;
            &owned
        }
    };
    let target = match all.iter().find(|w| &*w.name == name).cloned() {
        Some(worker) => worker,
        // A corrupt state file makes the worker invisible. `--forget` must
        // still be able to clean it up by its derived filename.
        None if forget => {
            // A crash can leave a tmux session without a record. Close the
            // session name spawn would have derived on this server.
            if let Ok(cfg) = Config::load(root) {
                let session = session_name(&cfg, &session_slug(name.trim(), 36));
                if let Ok(true) = tmux.session_state(&session) {
                    let _ = tmux.kill_session(&session);
                }
            }
            crate::registry::remove(root, name)?;
            // Also clean the cursors: the record this worker owned is gone.
            crate::inbox::remove_cursor(root, name)?;
            crate::messages::forget(root, name)?;
            return Ok(());
        }
        None => return Err(unknown_worker_error(name)),
    };
    // Children are separate tmux sessions and separate records. Closing a
    // parent without them would leave orphans that keep running and keep
    // reporting to a worker that no longer exists.
    let mut subtree = descendants_from(all, name);
    subtree.push(target);
    check_self_kill(root, &subtree, name, force)?;
    // Resolve the Prime roster once for the whole subtree. A shared daemon is
    // queried freshly: kill must not act on an active id cached two seconds
    // ago, especially after a resume changed that id.
    let needs_prime = subtree.iter().any(needs_prime_roster);
    // One fresh snapshot per distinct harness: alias `prime-fast` may point
    // at a different daemon than the built-in `prime`, so selecting the
    // first Prime-like record stopped the wrong installation.
    let mut prime: std::collections::HashMap<
        String,
        (crate::config::Harness, crate::prime::Snapshot),
    > = std::collections::HashMap::new();
    if needs_prime {
        let cfg = Config::load(root)?;
        for worker in subtree.iter().filter(|w| needs_prime_roster(w)) {
            if prime.contains_key(&*worker.harness) {
                continue;
            }
            let harness = cfg.harness(&worker.harness).ok_or_else(|| {
                format!(
                    "Prime harness `{}` is no longer configured",
                    display_safe(&worker.harness, false)
                )
            })?;
            let snapshot = crate::prime::load(harness);
            prime.insert(worker.harness.to_string(), (harness.clone(), snapshot));
        }
    }
    for worker in subtree {
        if needs_prime_roster(&worker) {
            let (harness, snapshot) = prime
                .get(&*worker.harness)
                .expect("Prime roster loaded for this worker harness");
            if !snapshot.resident_ready {
                // The daemon's socket is gone (or its roster is unreadable), so
                // there is no session left to stop. That must not strand the
                // pane and the record: the reap below is the only handle the
                // user has on a worker whose Prime side is already gone.
                let error = snapshot
                    .error
                    .clone()
                    .unwrap_or_else(|| "sessions --json failed".to_string());
                crate::log::warning(
                    "worker kill",
                    &format!(
                        "cannot resolve {}'s Prime session before stop: {}; closing the pane and record anyway",
                        display_safe(&worker.name, false),
                        display_safe(&error, false)
                    ),
                );
            } else if let Some(active_id) = snapshot.active_session_id(&worker) {
                // If stop fails, leave both the pane and the record intact so
                // the user can retry instead of losing the only handle on a
                // still-running Prime agent.
                crate::prime::stop(harness, active_id).map_err(|e| {
                    format!(
                        "cannot stop {}'s Prime session: {} (pane and record kept)",
                        display_safe(&worker.name, false),
                        display_safe(&e, false)
                    )
                })?;
            }
        }
        let handle = tmux_for(&worker);
        match handle.session_state(&worker.session) {
            Ok(true) => handle.kill_session(&worker.session)?,
            Ok(false) => {}
            Err(e) => {
                return Err(format!(
                    "cannot check tmux session `{}`: {}",
                    display_safe(&worker.session, false),
                    display_safe(&e, false)
                ))
            }
        }
        // A status report that raced the kill must not resurrect a live
        // status on the next refresh.
        let _ = std::fs::remove_file(crate::registry::status_channel(root, &worker.name));
        if forget {
            crate::registry::remove(root, &worker.name)?;
            // The record is gone, so its inbox cursor would be an orphan:
            // a later worker reusing the name must start from a clean slate.
            crate::inbox::remove_cursor(root, &worker.name)?;
            crate::messages::forget(root, &worker.name)?;
            if crate::harness::HarnessKind::from_name(&worker.harness).is_omp() {
                // Keep the transcript on plain kill so restart can resume it,
                // but a forgotten worker must not leak a conversation into a
                // future worker that reuses the session name.
                let _ =
                    std::fs::remove_dir_all(crate::harness::omp_session_dir(root, &worker.session));
            }
        } else {
            let mut worker = worker;
            worker.status = "killed".into();
            worker.updated = crate::util::now_secs();
            crate::registry::save(root, &worker)?;
        }
    }
    Ok(())
}
