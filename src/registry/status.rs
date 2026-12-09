use std::io::Write as _;
use super::lock::{lock, workers_dir};
use super::record::{can_transition, TransitionVia, Worker, SETTABLE_STATUSES};
use super::record_io::{file_stem, file_stem_into, read_worker};
use super::write::to_json;
use crate::util::{atomic_write_durable, display_safe, ensure_dir, now_secs, project_state_dir};
use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

/// Per-worker file a worker may write to report its own status.
/// Worker records (and the `mx_tools` policy inside them) are mounted
/// read-only to the worker, so a self-report travels through this channel
/// and the host merges it into the record.
pub(crate) fn status_channel(root: &Path, name: &str) -> PathBuf {
    project_state_dir(root)
        .join("status")
        .join(format!("{}.status", file_stem(name)))
}

/// Write a status channel. Called only when the record itself cannot be
/// written, which is every status write for a read-only caller.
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
    // The channel may be a bind-mounted regular file, but its
    // parent directory is still read-only: a temp file plus rename cannot
    // work there. `prepare_status_channel` has already replaced a symlink
    // before the bind, so an in-place truncate is the right write.
    if let Ok(meta) = fs::symlink_metadata(&path) {
        if !meta.file_type().is_file() {
            let _ = fs::remove_file(&path);
        }
    }
    fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&path)
        .and_then(|mut file| file.write_all(format!("{}\n{}\n", status, now_secs()).as_bytes()))
        .map_err(|e| {
            format!(
                "cannot write {}: {}",
                display_safe(&path.display().to_string(), false),
                display_safe(&e.to_string(), false)
            )
        })
}

/// `O_NOFOLLOW` for Linux (asm-generic and x86 value, `00400000`). Used to
/// refuse a symlink planted at a worker-writable status channel path. Spelled
/// here because the crate stays zero-dependency (no `libc`).
const O_NOFOLLOW: i32 = 0o400_000;

/// Merge the pending status channels into an already-loaded worker list and
/// persist the ones that changed. A worker that cannot write its own
/// record, so they report through `<root>/.mx/status/<stem>.status`
/// and the host applies it here. One pass: the caller has already paid for the
/// listing. Returns how many records were updated.
///
/// `complete` says whether `workers` is the whole registry. Only then may a
/// channel with no matching record be dropped: a caller handed one worker
/// (`read_worker`, an MCP objective filter) would otherwise delete every
/// other worker's pending report. An incomplete list still *applies* what it
/// can match and leaves the rest on disk for the pass that reads them.
pub(crate) fn merge_status_channels_into(root: &Path, workers: &mut [Worker], complete: bool) -> usize {
    let dir = project_state_dir(root).join("status");
    let Ok(entries) = fs::read_dir(&dir) else {
        return 0;
    };
    // Collect the channel paths first: a refresh with no pending report (the
    // common case) must not pay for the name index at all.
    let mut channels: Vec<PathBuf> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|x| x.to_str()) == Some("status") {
            channels.push(path);
        }
    }
    if channels.is_empty() {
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
    for path in channels {
        // The channel is worker-writable: refuse a symlink and cap the read so
        // a planted link to /dev/zero cannot stall the 2 s refresh.
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.file_type().is_file() || meta.len() > 4096 {
            let _ = fs::remove_file(&path);
            continue;
        }
        // Re-open by the same path with O_NOFOLLOW: the worker controls this
        // directory and could replace the regular file with a symlink to
        // /dev/zero between the `symlink_metadata` above and a plain open,
        // which would then read forever and stall the 2 s refresh. O_NOFOLLOW
        // refuses that final-component symlink (ELOOP), and `.take(4096)`
        // bounds the read on the very same descriptor, so even a racing
        // replacement cannot exceed the cap.
        let Ok(file) = fs::OpenOptions::new()
            .read(true)
            .custom_flags(O_NOFOLLOW)
            .open(&path)
        else {
            continue;
        };
        let mut text = String::new();
        if file.take(4096).read_to_string(&mut text).is_err() {
            continue;
        }
        let mut lines = text.lines();
        let Some(status) = lines.next().map(str::trim) else {
            continue;
        };
        // Channel vocabulary is the settable one (SPEC-01 §3.1): `killed`
        // in particular is never a channel target - only `mx worker kill`
        // writes it. A refused report is consumed and logged once (D5),
        // never retried and never applied.
        if !SETTABLE_STATUSES.contains(&status) {
            crate::log::warning(
                "status channel",
                &format!(
                    "status report `{}` refused via Channel: not a settable status",
                    display_safe(status, false)
                ),
            );
            let _ = fs::remove_file(&path);
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let Some(&i) = index.get(stem) else {
            // Not in this caller's slice. Only a full listing can conclude the
            // record is gone; a filtered one must leave the report for the
            // pass that does hold it.
            if complete {
                let _ = fs::remove_file(&path);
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
            let _ = fs::remove_file(&path);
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
                    }) { record_path } else {
                        // A missing listing is a read error, not proof the
                        // record is gone: keep the channel for the next
                        // pass. Otherwise the record is gone (a concurrent
                        // forget removed it) — drop the channel and never
                        // recreate it from this stale snapshot.
                        if scan.is_none() {
                            continue;
                        }
                        let _ = fs::remove_file(&path);
                        continue;
                    }
                }
            };
            let Ok(_lock) = lock(root) else {
                continue;
            };
            // Re-read the live record under the lock: the location above ran
            // before the lock was held, so a concurrent write may have changed
            // or removed it. Match identity (created + session) against the
            // snapshot, as `restart_with` does.
            let live = match read_worker(&record_path) {
                Ok(live) if *live.name == *w.name => live,
                // Gone or replaced since location: keep the channel for the
                // pass that holds the fresh record rather than risk a wrong
                // write.
                _ => continue,
            };
            if live.created != w.created || live.session != w.session {
                // A different worker now holds this name (killed and respawned).
                // Its status is not ours to write; leave the channel for the
                // pass that holds the fresh record.
                continue;
            }
            // The snapshot was read before the lock, so the live record may
            // already be newer than this report: writing it would be the same
            // regression the snapshot check above just ruled out.
            if updated < live.updated {
                let _ = fs::remove_file(&path);
                continue;
            }
            // Judge the transition on the FRESH record (SPEC-01 §3.5/§6):
            // a report that would revive a terminal or move a `pending`
            // worker is refused - consumed and logged once (D5), the
            // record is left untouched. Judging the snapshot instead
            // would let a concurrent settle slip a revival through.
            if !can_transition(&live.status, status, TransitionVia::Channel) {
                crate::log::warning(
                    "status channel",
                    &format!(
                        "status transition `{}` -> `{}` refused via Channel for worker `{}`: report consumed, record unchanged",
                        display_safe(&live.status, false),
                        display_safe(status, false),
                        display_safe(&live.name, false)
                    ),
                );
                let _ = fs::remove_file(&path);
                continue;
            }
            // Apply the report onto the FRESH record so unrelated fields a
            // concurrent writer just changed survive, then persist that.
            let mut fresh = live;
            fresh.status = super::record::intern(status);
            fresh.updated = updated.max(fresh.updated);
            // A status merge is not crash-critical: skip the two fsyncs
            // `save` pays (the record is rebuilt from the channel on the next
            // pass if a crash loses it) and write atomically without them.
            let text = to_json(&fresh);
            if atomic_write_durable(&record_path, &text, false).is_ok() {
                // Keep the caller's snapshot truthful about what was persisted.
                w.status = fresh.status.clone();
                w.updated = fresh.updated;
                let _ = fs::remove_file(&path);
                persisted += 1;
            }
            // On failure the in-memory record is left as it was (the snapshot
            // stays truthful) and the channel is kept for the next run.
        } else {
            let _ = fs::remove_file(&path);
        }
    }
    persisted
}
