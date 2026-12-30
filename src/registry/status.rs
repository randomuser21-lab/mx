use super::lock::{lock, workers_dir};
use super::record::{can_transition, TransitionVia, Worker, SETTABLE_STATUSES};
use super::record_io::read_worker;
use super::write::to_json;
use crate::util::{
    atomic_write_durable, display_safe, ensure_dir, now_secs, project_state_dir, random_id,
    O_NOFOLLOW, O_NONBLOCK,
};
use crate::util::{file_stem, file_stem_into};
use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Per-worker file a worker may write to report its own status.
/// Worker records are mounted read-only to the worker, so a self-report
/// travels through this channel and the host merges it into the record.
pub(crate) fn status_channel(root: &Path, name: &str) -> PathBuf {
    project_state_dir(root)
        .join("status")
        .join(format!("{}.status", file_stem(name)))
}

/// Write a status channel. Called only when the record itself cannot be
/// written, which is every status write for a read-only caller.
///
/// RG-03: the report is published by temp-file + rename in the channel
/// directory, never by truncating the live channel in place while a merge
/// may be reading it. The temp file lands under a `create_new` unique name
/// (see `atomic_write_durable`), so a concurrent writer's report replaces
/// the channel atomically and a merge that already claimed the previous
/// file cannot tear the new one — and vice versa. The old
/// bind-mounted-channel shape (a writable file in a read-only directory,
/// where no rename is possible) died with the sandbox subsystem that
/// created it. A directory that refuses the rename is an error, never an
/// in-place write: truncating the live channel while a merge samples it hands
/// that merge half a report.
pub(crate) fn write_status_channel(root: &Path, name: &str, status: &str) -> Result<(), String> {
    let path = status_channel(root, name);
    if let Some(parent) = path.parent() {
        ensure_dir(parent).map_err(|e| {
            format!(
                "cannot create {}: {}",
                display_safe(&parent.display().to_string(), false),
                display_safe(&e.to_string(), false)
            )
        })?;
    }
    let content = format!("{}\n{}\n", status, now_secs());
    match atomic_write_durable(&path, &content, false) {
        Ok(()) => Ok(()),
        // Rename refused. There used to be an in-place truncate fallback for
        // one bind-mounted shape (a writable file in a read-only directory);
        // the sandbox subsystem that produced it is gone, and the fallback was
        // a torn write: a merge that sampled the channel while it was being
        // truncated read half a report (audit C5). Publishing a status report
        // is one atomic rename or nothing.
        Err(primary) => Err(format!(
            "cannot write {}: {}",
            display_safe(&path.display().to_string(), false),
            display_safe(&primary.to_string(), false)
        )),
    }
}

/// Identity of one claimed channel file exactly as parsed: inode, length
/// and modification time. A staging file is unlinked only when it still
/// carries this stamp — a worker that replaced the staging path in the
/// claim window (the directory is worker-writable) must not lose the
/// replacement to the unlink of the file we read.
type ChannelStamp = (u64, u64, u64);

fn channel_stamp(meta: &fs::Metadata) -> ChannelStamp {
    (
        meta.ino(),
        meta.len(),
        meta.modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX)),
    )
}

/// One status report claimed out of the channel directory by rename.
/// `channel` is where a not-yet-consumable report belongs; `staging` is
/// the unique name this pass claimed it under. `reclaimed` marks a staging
/// file left by an earlier crashed pass, collected again here.
struct ClaimedChannel {
    staging: PathBuf,
    channel: PathBuf,
    stem: String,
    reclaimed: bool,
}

/// Sequence making claim names unique within this process; pid + random
/// id make them unique across processes.
static CLAIM_SEQ: AtomicU64 = AtomicU64::new(0);

/// The worker stem of a channel file name (`<stem>.status`) or of one of
/// this module's claim names (`.<stem>.status.claiming-<pid>-<seq>-<id>`).
fn channel_stem_of(file_name: &str) -> Option<String> {
    if let Some(rest) = file_name.strip_prefix('.') {
        return rest
            .split_once(".status.claiming-")
            .map(|(stem, _)| stem.to_string());
    }
    file_name.strip_suffix(".status").map(str::to_string)
}

fn is_claim_staging(file_name: &str) -> bool {
    file_name.starts_with('.') && file_name.contains(".status.claiming-")
}

/// Whether a claim taken at `claimed_at` is too old for a live merge to own.
pub(super) fn claim_is_abandoned(claimed_at: i64, now: u64) -> bool {
    u64::try_from(claimed_at).is_ok_and(|at| now.saturating_sub(at) > 60)
}

/// Claim one channel file by renaming it to a staging name unique to this
/// pass: the rename is the atomic take, so a report written afterwards —
/// through any protocol — lands on a fresh channel file and survives for
/// the next pass instead of being unlinked unread.
fn claim_channel(
    source: &Path,
    channel: &Path,
    stem: String,
    reclaimed: bool,
) -> Option<ClaimedChannel> {
    let seq = CLAIM_SEQ.fetch_add(1, Ordering::Relaxed);
    let staging = channel.with_file_name(format!(
        ".{}.claiming-{}-{}-{}",
        channel
            .file_name()
            .map_or_default(|n| n.to_string_lossy().into_owned()),
        std::process::id(),
        seq,
        random_id()
    ));
    fs::rename(source, &staging).ok()?;
    Some(ClaimedChannel {
        staging,
        channel: channel.to_path_buf(),
        stem,
        reclaimed,
    })
}

/// Unlink a claimed file only if it is still exactly the file that was
/// parsed (inode, length and mtime re-verified against the descriptor we
/// read). A changed staging path is left for the next pass to claim and
/// judge on its own content, never deleted as a side effect of this one.
fn remove_claimed(claimed: &ClaimedChannel, stamp: ChannelStamp) {
    if let Ok(meta) = fs::symlink_metadata(&claimed.staging) {
        if channel_stamp(&meta) == stamp {
            let _ = fs::remove_file(&claimed.staging);
        }
    }
}

/// Give a claimed report back when this pass cannot consume it (a filtered
/// listing, a vanished listing error, a failed lock or persist).
/// `hard_link` fails rather than overwriting when a newer report already
/// landed on the channel path, so the put-back can never destroy that
/// newer file: the claimed staging file then stays where a later pass
/// reclaims it (see the staging collection in the merge) and the stale
/// check there discards it once the newer report has landed.
fn put_back(claimed: &ClaimedChannel) {
    if fs::hard_link(&claimed.staging, &claimed.channel).is_ok() {
        let _ = fs::remove_file(&claimed.staging);
    }
}

/// Log one malformed status report. Vocabulary and transition refusals are
/// logged by the LC-01 paths in the merge and must not be logged twice;
/// this covers only reports that never reach a judged status: not a
/// regular file, past the size cap, unreadable, or empty.
fn warn_invalid_report(claimed: &ClaimedChannel, why: &str) {
    crate::log::warning(
        "status channel",
        &format!(
            "status report in {} refused: {}",
            display_safe(&claimed.channel.display().to_string(), false),
            display_safe(why, false)
        ),
    );
}

/// Log a report that a newer record outranks, unless they agree. Without the
/// line, a worker whose `done` was dropped is a `wait` that never ends.
fn warn_stale_report(record: &Worker, status: &str, reported: u64) {
    if status != &*record.status {
        crate::log::warning(
            "status channel",
            &format!(
                "status report `{}` for `{}` dropped: report ts {} is older than the record's updated {}",
                display_safe(status, false),
                display_safe(&record.name, false),
                reported,
                record.updated
            ),
        );
    }
}

/// Merge the pending status channels into an already-loaded worker list and
/// persist the ones that changed. A worker that cannot write its own
/// record, so they report through `<root>/.mx/status/<stem>.status`
/// and the host applies it here. One pass: the caller has already paid for the
/// listing. Returns how many records were updated.
///
/// RG-03 claim protocol: every report is first renamed to a staging name
/// unique to this pass (`claim_channel`), then read through that name
/// with `O_NOFOLLOW` and a bounded read on the same descriptor. A report
/// written between the claim and the consumption therefore lands on a
/// fresh channel file — never on the inode being parsed — so the read ->
/// unlink window of the old protocol cannot lose it. A claimed file is
/// unlinked only when its inode/length/mtime still match the descriptor
/// that was parsed (`remove_claimed`); a report this pass cannot consume
/// goes back without overwriting a newer channel file (`put_back`).
/// Staging files a crashed pass left behind are collected again once they
/// are older than a live merge could still own, so a crash mid-merge
/// strands a report for at most that age instead of forever. Malformed
/// reports (not a regular file, oversized, unreadable, empty) are logged
/// once here and consumed; vocabulary/transition refusals keep the single
/// LC-01 log line — consumed and logged there, never twice.
///
/// `complete` says whether `workers` is the whole registry. Only then may a
/// channel with no matching record be dropped: a caller handed one worker
/// (`mx worker list --objective`, a partial listing) would otherwise delete every
/// other worker's pending report. An incomplete list still *applies* what it
/// can match and does not touch the rest.
pub(crate) fn merge_status_channels_into(
    root: &Path,
    workers: &mut [Worker],
    complete: bool,
) -> usize {
    let dir = project_state_dir(root).join("status");
    // Crashed writers' `atomic_write` temps (`<file>.tmp.<pid>.<rand>`) are
    // swept by the one rule `ensure_state` uses for the record directories,
    // not by a second copy of it: two copies of "old enough" drift apart and
    // one of them stops removing anything.
    super::lock::sweep_temp_files(&dir);
    let Ok(entries) = fs::read_dir(&dir) else {
        return 0;
    };
    // Collect the channel paths first: a refresh with no pending report (the
    // common case) must not pay for the name index at all. A claim staging
    // file is collected only when it is too old for a live merge to own:
    // a concurrent merger may still be mid-pass on a fresh one, and
    // stealing it would make that pass read a vanished path. Crashed
    // writers' `atomic_write` temps (`<file>.tmp.<pid>.<rand>`) are swept
    // past the same one-hour bar the record temps use.
    let mut sources: Vec<PathBuf> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if path.extension().and_then(|x| x.to_str()) == Some("status") {
            sources.push(path);
        } else if is_claim_staging(file_name) {
            // `ctime`, not `mtime`: the claiming rename sets it, while the
            // mtime is when the report was written, which can be long before a
            // live merge claimed it.
            let stale = fs::symlink_metadata(&path)
                .is_ok_and(|m| claim_is_abandoned(m.ctime(), now_secs()));
            if stale {
                sources.push(path);
            }
        }
        // `.tmp.` files were swept above, before this listing.
    }
    if sources.is_empty() {
        return 0;
    }
    // Reuse key: file stem -> worker index, with every stem appended to one
    // buffer and keyed by a slice of it, so the whole index costs one
    // allocation instead of a `String` per worker.
    let mut stems = String::new();
    let mut ranges: Vec<(usize, usize)> = Vec::with_capacity(workers.len());
    for w in workers.iter() {
        let start = stems.len();
        file_stem_into(&w.name, &mut stems);
        ranges.push((start, stems.len()));
    }
    let index: HashMap<&str, usize> = ranges
        .iter()
        .enumerate()
        .map(|(i, &(start, end))| (&stems[start..end], i))
        .collect();
    let mut persisted = 0;
    // A fallback listing, built at most once per pass and outside the lock, so
    // locating a renamed record never parses the whole registry while the
    // exclusive lock is held (which would block a concurrent save/spawn).
    let mut scan: Option<Vec<(String, PathBuf)>> = None;
    for source in sources {
        let Some(file_name) = source.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let reclaimed = is_claim_staging(file_name);
        let Some(stem) = channel_stem_of(file_name) else {
            continue;
        };
        // Taking a report only to put it back would hide it from a caller that
        // can use it.
        if !complete && !index.contains_key(stem.as_str()) {
            continue;
        }
        let channel = dir.join(format!("{stem}.status"));
        let Some(claimed) = claim_channel(&source, &channel, stem, reclaimed) else {
            continue;
        };
        // The claimed staging file is worker-writable territory: refuse a
        // symlink and cap the read on the opened descriptor, exactly as
        // the channel path itself was treated before the claim rename.
        let file = match fs::OpenOptions::new()
            .read(true)
            .custom_flags(O_NOFOLLOW | O_NONBLOCK)
            .open(&claimed.staging)
        {
            Ok(file) => file,
            Err(e) => {
                if claimed.reclaimed {
                    // A claim we just adopted cannot be opened: its owner
                    // may still be finishing the pass that left it, or it
                    // was replaced under us. Put it back untouched rather
                    // than judging a file we never read invalid.
                    put_back(&claimed);
                } else {
                    warn_invalid_report(&claimed, &format!("not a readable regular file ({e})"));
                    let _ = fs::remove_file(&claimed.staging);
                }
                continue;
            }
        };
        let Ok(meta) = file.metadata() else {
            if claimed.reclaimed {
                put_back(&claimed);
            } else {
                warn_invalid_report(&claimed, "cannot stat the claimed report");
                let _ = fs::remove_file(&claimed.staging);
            }
            continue;
        };
        let stamp = channel_stamp(&meta);
        if !meta.file_type().is_file() || meta.len() > 4096 {
            warn_invalid_report(&claimed, "not a regular file or past the 4096 byte cap");
            remove_claimed(&claimed, stamp);
            continue;
        }
        // `.take(4096 + 1)` on this very descriptor bounds the read even if
        // the file grows after the fstat; one byte past the cap proves the
        // report is oversized without ever holding more than the cap.
        let mut bytes = Vec::new();
        let read_ok = file.take(4097).read_to_end(&mut bytes).is_ok() && bytes.len() <= 4096;
        let text = if read_ok {
            String::from_utf8(bytes).ok()
        } else {
            None
        };
        let Some(text) = text else {
            warn_invalid_report(&claimed, "unreadable or past the 4096 byte cap");
            remove_claimed(&claimed, stamp);
            continue;
        };
        let mut lines = text.lines();
        let Some(status) = lines.next().map(str::trim) else {
            warn_invalid_report(&claimed, "empty report");
            remove_claimed(&claimed, stamp);
            continue;
        };
        // Channel vocabulary is the settable one (SPEC-01 §3.1): `killed`
        // in particular is never a channel target - only `mx worker kill`
        // writes it. A refused report is consumed and logged once (D5),
        // never retried and never applied. This is the one log line for a
        // vocabulary refusal (LC-01) — no second warning from this pass.
        if !SETTABLE_STATUSES.contains(&status) {
            crate::log::warning(
                "status channel",
                &format!(
                    "status report `{}` refused via Channel: not a settable status",
                    display_safe(status, false)
                ),
            );
            remove_claimed(&claimed, stamp);
            continue;
        }
        let Some(&i) = index.get(claimed.stem.as_str()) else {
            // A full listing leaves out a record that did not parse and one
            // that is younger than itself, so the report only goes when the
            // record file is gone too.
            if super::may_have_record(&workers_dir(root), &claimed.stem) {
                put_back(&claimed);
            } else {
                remove_claimed(&claimed, stamp);
            }
            continue;
        };
        let updated = lines
            .next()
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or_else(now_secs);
        let w = &mut workers[i];
        // A channel older than the record it would overwrite is stale: a newer
        // status is already on disk, and applying this one would move the
        // status backwards while `updated` stayed at the newer value.
        if updated < w.updated {
            warn_stale_report(w, status, updated);
            remove_claimed(&claimed, stamp);
            continue;
        }
        if status != &*w.status || updated > w.updated {
            // Locate the live record without scanning the whole registry under
            // the lock. The worker's own file name is the common case; a
            // renamed or legacy record falls back to a listing built outside
            // the lock and reused across the pass. The record itself is always
            // re-read fresh under the lock before it is written, so a
            // concurrent save/spawn/kill is never clobbered.
            let direct = workers_dir(root).join(format!("{}.json", file_stem(&w.name)));
            let record_path = match read_worker(&direct) {
                Ok(live) if *live.name == *w.name => direct,
                _ => {
                    // Renamed or legacy record: its file name is not the
                    // canonical `file_stem(name)`, so the direct path above does
                    // not exist. Resolve the real path by content, the same way
                    // `remove` does, instead of rebuilding another canonical
                    // path that would miss it and drop the report.
                    if scan.is_none() {
                        scan = super::store::record_paths(root).ok();
                    }
                    if let Some(record_path) = scan.as_ref().and_then(|paths| {
                        paths
                            .iter()
                            .find(|(n, _)| n == &*w.name)
                            .map(|(_, p)| p.clone())
                    }) {
                        record_path
                    } else {
                        // A missing listing is a read error, and an unreadable
                        // record file is still a record: keep the channel for
                        // the next pass. Otherwise the record is gone (a concurrent
                        // forget removed it) — drop the channel and never
                        // recreate it from this stale snapshot.
                        if scan.is_none()
                            || super::may_have_record(&workers_dir(root), &claimed.stem)
                        {
                            put_back(&claimed);
                            continue;
                        }
                        remove_claimed(&claimed, stamp);
                        continue;
                    }
                }
            };
            let Ok(_lock) = lock(root) else {
                put_back(&claimed);
                continue;
            };
            // Re-read the live record under the lock: the location above ran
            // before the lock was held, so a concurrent write may have changed
            // or removed it. Match identity (session + incarnation token,
            // via `same_incarnation`) against the snapshot, as
            // `restart_with` does.
            let live = match read_worker(&record_path) {
                Ok(live) if *live.name == *w.name => live,
                // Gone or replaced since location: keep the channel for the
                // pass that holds the fresh record rather than risk a wrong
                // write.
                _ => {
                    put_back(&claimed);
                    continue;
                }
            };
            if !live.same_incarnation(w) {
                // A different worker now holds this name (killed and respawned).
                // Its status is not ours to write; leave the channel for the
                // pass that holds the fresh record.
                put_back(&claimed);
                continue;
            }
            // The snapshot was read before the lock, so the live record may
            // already be newer than this report: writing it would be the same
            // regression the snapshot check above just ruled out.
            if updated < live.updated {
                warn_stale_report(&live, status, updated);
                remove_claimed(&claimed, stamp);
                continue;
            }
            // Judge the transition on the FRESH record (SPEC-01 §3.5/§6):
            // a report that would revive a terminal or move a `pending`
            // worker is refused - consumed and logged once (D5), the
            // record is left untouched. Judging the snapshot instead
            // would let a concurrent settle slip a revival through.
            if !can_transition(live.reported_status(), status, TransitionVia::Channel) {
                crate::log::warning(
                    "status channel",
                    &format!(
                        "status transition `{}` -> `{}` refused via Channel for worker `{}`: report consumed, record unchanged",
                        display_safe(&live.status, false),
                        display_safe(status, false),
                        display_safe(&live.name, false)
                    ),
                );
                remove_claimed(&claimed, stamp);
                continue;
            }
            // Apply the report onto the FRESH record so unrelated fields a
            // concurrent writer just changed survive, then persist that.
            let prev_status = live.status.clone();
            let mut fresh = live;
            fresh.status = super::record::intern(status);
            fresh.turn_failures = 0;
            fresh.clear_launch_marks(status == "done");
            fresh.updated = updated.max(fresh.updated);
            // The report is unlinked right after, so a new status must be on
            // disk by then. Losing a mere timestamp in a crash is harmless.
            let status_changed = prev_status != fresh.status;
            let text = to_json(&fresh);
            if atomic_write_durable(&record_path, &text, status_changed).is_ok() {
                // Keep the caller's snapshot truthful about what was persisted.
                w.status = fresh.status.clone();
                w.turn_failures = 0;
                w.launch = fresh.launch.clone();
                w.updated = fresh.updated;
                if status_changed {
                    super::events::record_transition(root, &fresh, &prev_status, None);
                }
                remove_claimed(&claimed, stamp);
                persisted += 1;
            } else {
                // On failure the in-memory record is left as it was (the snapshot
                // stays truthful) and the claimed report goes back for the
                // next pass.
                put_back(&claimed);
            }
        } else {
            remove_claimed(&claimed, stamp);
        }
    }
    persisted
}
