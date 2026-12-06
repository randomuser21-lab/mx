//! Outbound message log: the durable mirror of the outbox.
//!
//! `worker::send_as` types text into a worker's pane and, until now, forgot
//! it: an orchestrator steering six children had no record of what it sent,
//! to whom or when. Every successful send now appends one JSON line to
//! `<root>/.mx/workers/<stem>.messages.jsonl`, and the same
//! cursor discipline as the inbox reads it back: `--json` hands out an
//! encoded cursor and `--since` replays from it without moving the stored
//! position. Like OUTBOX.jsonl the file is append-only, because a stored
//! cursor points into it by byte offset; a rewrite would shift every byte
//! the cursor refers to.
//!
//! A failed send writes nothing: the log records deliveries, not intents.

use crate::inbox::{Options, Outcome};
use crate::registry::{self, Worker};
use crate::util::display_safe;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{Read, Seek, Write};
use std::path::{Path, PathBuf};

/// `<root>/.mx/workers/<stem>.messages.jsonl`.
pub fn log_path(root: &Path, name: &str) -> PathBuf {
    let mut out = PathBuf::new();
    log_path_into(root, name, &mut out);
    out
}

/// [`log_path`] into a caller-owned buffer, reusing its allocation.
///
/// The borrowed form of the same path: the file stem is hashed into a scratch
/// `String` and pushed, so a caller that builds one path per worker per pass
/// (the dashboard's feed scan) allocates no `String` and no second `PathBuf`
/// per worker. The bytes are exactly [`log_path`]'s.
pub(crate) fn log_path_into(root: &Path, name: &str, out: &mut PathBuf) {
    log_path_into_dir(
        &registry::workers_dir(root),
        name,
        &mut String::new(),
        out,
    )
}

/// [`log_path`] against an already-resolved workers directory.
///
/// `dir` is `registry::workers_dir(root)`, which canonicalizes the project
/// root: a caller walking many workers resolves it once per pass and hands it
/// here, with `stem` as the scratch for [`registry::file_stem_into`].
pub(crate) fn log_path_into_dir(dir: &Path, name: &str, stem: &mut String, out: &mut PathBuf) {
    // `file_stem_into` appends, so a reused scratch must be cleared first; the
    // suffix goes into the same component so the push stays a single path
    // segment (`<stem>.messages.jsonl`), not a `<stem>/.messages.jsonl` child.
    stem.clear();
    registry::file_stem_into(name, stem);
    stem.push_str(".messages.jsonl");
    out.clear();
    out.push(dir);
    out.push(stem.as_str());
}

/// `<root>/.mx/workers/<stem>.messages.cursor`.
pub fn cursor_path(root: &Path, name: &str) -> PathBuf {
    registry::workers_dir(root).join(format!("{}.messages.cursor", registry::file_stem(name)))
}

/// Drop the cursor (and the log) a forgotten worker leaves behind, so a
/// later worker reusing the name starts from a clean slate instead of
/// inheriting a foreign conversation. Called by `mx worker kill --forget`.
pub fn forget(root: &Path, name: &str) -> Result<(), String> {
    let ignore_missing = |path: &Path, what: &str| -> Result<(), String> {
        match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!(
                "cannot remove {}: {}",
                what,
                display_safe(&e.to_string(), false)
            )),
        }
    };
    ignore_missing(&cursor_path(root, name), "messages cursor")?;
    ignore_missing(&log_path(root, name), "messages log")?;
    Ok(())
}

/// True when the worker has a message log, even an empty one.
pub fn has_log(root: &Path, name: &str) -> bool {
    log_path(root, name).is_file()
}

/// One delivered message, as `worker::send` records it. Every field is
/// always written: a reader parses this shape, so a key that disappears
/// when it is empty turns a read into a presence check.
pub fn line(to: &str, from: &str, text: &str) -> String {
    format!(
        "{{\"kind\":\"message\",\"ts\":{},\"from\":{},\"to\":{},\"text\":{}}}",
        crate::util::now_secs(),
        registry::json_string(from),
        registry::json_string(to),
        // `json_string` escapes \n and \r, so a multiline message still
        // records as one physical line and the reader keeps its line
        // numbering.
        registry::json_string(text)
    )
}

/// Append one delivered message to the worker's log.
///
/// Append-only, same reasoning as the outbox: a cursor points into this
/// file by byte offset and a rewrite would shift it. Called only after a
/// send succeeded, so the log records what landed, not what was aimed.
pub fn append(root: &Path, name: &str, from: &str, text: &str) -> Result<PathBuf, String> {
    let first = match append_to(root, name, from, text) {
        Ok(path) => return Ok(path),
        Err(first) => first,
    };
    // A worker that cannot write the shared workers directory queues the
    // message beside its own OUTBOX instead; the host drains the queue on
    // refresh, so a queued line is a pending delivery, not a failure.
    let worker = if from.trim().is_empty() {
        // The bare CLI names no sender; the caller's own identity decides
        // which queue is writable.
        crate::worker::caller_identity(root)
            .and_then(|who| registry::find(root, &who).ok().flatten())
    } else {
        registry::find(root, from).ok().flatten()
    };
    let Some(worker) = worker else {
        return Err(first);
    };
    crate::inbox::append_line_path(&maildrop_path(&worker), &line(name, from, text))
        .map_err(|queue| format!("{first}; queueing it failed too: {queue}"))
}

/// Rotate the message log to `.1` before it grows past this, the same
/// rotate-to-`.1` mechanism `crate::log` uses for the diagnostics log. A
/// long-lived worker would otherwise accumulate its log without bound.
///
/// The cap sits above [`crate::inbox`]'s 4 MiB channel read cap so a single
/// large maildrop batch (delivered line by line through `append_to`) never
/// rotates mid-drain: one `.1` slot cannot hold two batches, so rotating
/// inside one would drop the earlier lines.
const MESSAGE_LOG_MAX: u64 = 8 << 20;

fn append_to(root: &Path, to: &str, from: &str, text: &str) -> Result<PathBuf, String> {
    let path = log_path(root, to);
    // Bound the append-only log by rotation: a reader whose cursor the rename
    // left past the fresh file resets to the start, the same path
    // `read_channel` already takes for a truncated log.
    crate::inbox::rotate_past(&path, MESSAGE_LOG_MAX);
    crate::inbox::append_line_path(&path, &line(to, from, text))
}

/// Bytes one drain pass reads from a queue before re-streaming the rest.
const MAILDROP_READ_CAP: usize = 4 << 20;

/// `<worker dir>/sandbox/<component>/MESSAGES.jsonl`: the outbound queue a
/// worker can write. The host moves each line into the recipient's
/// log (`drain_maildrops`) and removes the queue.
pub fn maildrop_path(worker: &Worker) -> PathBuf {
    let mut out = PathBuf::new();
    maildrop_path_into(worker, &mut out);
    out
}

/// [`maildrop_path`] into a caller-owned buffer, reusing its allocation.
///
/// `drain_maildrops` builds one path per worker per pass, and the common case
/// (no queue) only needs it for the existence check: refilling one scratch
/// `PathBuf` per worker keeps that pass free of a fresh allocation per worker.
/// The bytes are exactly [`maildrop_path`]'s.
pub(crate) fn maildrop_path_into(worker: &Worker, out: &mut PathBuf) {
    // Reuse the outbox path's buffer, then swap the file name in place, so no
    // second `PathBuf` is allocated per worker per drain pass.
    crate::inbox::outbox_path_into_buf(&worker.name, &worker.dir, out);
    out.set_file_name("MESSAGES.jsonl");
}

/// Deliver every queued message whose sender and recipient are known workers.
///
/// The queue is worker-controlled, so the sender is taken from the record
/// that owns the queue, never from the line: a worker cannot forge
/// a message from another name.
///
/// Work per pass is bounded: at most [`MAILDROP_READ_CAP`] bytes are parsed at
/// a time, an unterminated line longer than that is skipped instead of
/// wedging the queue, and a queue past [`MAILDROP_MAX`] is ignored entirely.
/// Lines that can never be delivered (bad JSON, unknown recipient) are
/// dropped with one warning per pass; only a line whose write into the
/// recipient log failed is put back.
///
/// `complete` says whether `workers` is the whole registry. A partial slice
/// (a subtree listing) must not drop a line whose recipient lives outside it:
/// such a line is requeued for the pass that holds the recipient, the same
/// rule the status-channel merge applies. Only a complete pass concludes a
/// recipient is gone and drops the line.
pub fn drain_maildrops(root: &Path, workers: &[Worker], complete: bool) -> usize {
    let mut delivered = 0;
    // The loop below binds a local `complete` (byte count of whole lines), so
    // keep the "is this the whole registry" flag under its own name.
    let whole_registry = complete;
    // Recipient names never change during a drain: build the lookup set once
    // so each queued line is an O(1) membership test instead of an O(n) scan
    // over every worker.
    let known: HashSet<&str> = workers.iter().map(|w| w.name.as_ref()).collect();
    // Bytes delivered to each recipient so far this pass. A single pass can
    // read up to MAILDROP_MAX (64 MiB) from one queue, but the log rotates to
    // a single `.1` slot at MESSAGE_LOG_MAX (8 MiB): delivering more than the
    // cap to one recipient in one pass would rotate twice and overwrite the
    // earlier lines. Stop at the cap and requeue the rest for the next pass.
    let mut delivered_bytes: HashMap<String, u64> = HashMap::new();
    // One scratch buffer refilled per worker: the common case (no queue) only
    // needs the path for the existence check, so the pass allocates no fresh
    // `PathBuf` per worker.
    let mut path = PathBuf::new();
    for (index, worker) in workers.iter().enumerate() {
        // Two hosts (dashboard plus a CLI) must not deliver the same line
        // twice, so the lock is taken per worker rather than held across the
        // whole sweep: a slow multi-worker drain must not block a concurrent
        // spawn/kill/list/save for up to 10 s. A read-only caller cannot take
        // the lock, and has no queue of its own to drain, so it skips.
        let Ok(_lock) = crate::registry::lock(root) else {
            continue;
        };
        let mut delivered_here = 0usize;
        maildrop_path_into(worker, &mut path);
        // The common case is no queue at all, so the cheap existence check
        // comes first: `reclaim_stale_draining` walks the whole directory, and
        // one walk per worker per 2 s refresh is what this pass must not cost.
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.file_type().is_file() {
            continue;
        }
        // A crash mid-drain leaves the claimed `.<queue>.draining-<pid>-<idx>`
        // file behind with no live owner; the lines in it would never be
        // delivered. Under the lock no other drainer is live, so reclaim any
        // stale claim back to the queue path before reading it. Only a live
        // queue needs it: with no queue there is nothing to deliver, so an
        // orphaned claim waits here until a queue exists again.
        if let Some(dir) = path.parent() {
            reclaim_stale_draining(dir);
        }
        if meta.len() > MAILDROP_MAX {
            warn_once(
                &path,
                &format!(
                    "ignoring {} ({} bytes): past the {} byte maildrop limit",
                    display_safe(&path.display().to_string(), false),
                    meta.len(),
                    MAILDROP_MAX
                ),
            );
            continue;
        }
        // Claim the queue with a rename: the sender opens the path afresh for
        // every line, so anything it appends after this point lands in a new
        // file and is left for the next drain. Reading and then rewriting the
        // shared path instead lost any line appended in between.
        let claimed = path.with_file_name(format!(
            ".{}.draining-{}-{}",
            path.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            std::process::id(),
            index
        ));
        if fs::rename(&path, &claimed).is_err() {
            // A persistent failure (a read-only directory) would otherwise
            // strand the queue forever with no trace: warn once per path.
            warn_once(
                &path,
                &format!(
                    "could not claim `{}` for draining; it stays queued",
                    display_safe(&path.display().to_string(), false)
                ),
            );
            continue;
        }
        let Ok(mut file) = fs::File::open(&claimed) else {
            let _ = fs::rename(&claimed, &path);
            warn_once(
                &path,
                &format!(
                    "could not open claimed queue `{}`; it stays queued",
                    display_safe(&path.display().to_string(), false)
                ),
            );
            continue;
        };
        let Ok(claimed_meta) = file.metadata() else {
            let _ = fs::rename(&claimed, &path);
            warn_once(
                &path,
                &format!(
                    "could not stat claimed queue `{}`; it stays queued",
                    display_safe(&path.display().to_string(), false)
                ),
            );
            continue;
        };
        if !claimed_meta.file_type().is_file() {
            let _ = fs::rename(&claimed, &path);
            continue;
        }
        let size = claimed_meta.len();
        let cap = MAILDROP_READ_CAP as u64;
        let mut offset = 0u64;
        let mut buffer = Vec::new();
        // Undelivered lines are streamed to a temp file beside the claim and
        // renamed to `path` once the whole batch is confirmed good. Streaming
        // (instead of buffering in memory) keeps memory bounded even when a
        // whole MAILDROP_MAX (64 MiB) queue is undeliverable; the rename keeps
        // the write atomic, so a partial file never appears at `path` for a
        // later reclaim to fold back in and duplicate. A fully delivered batch
        // leaves the temp file empty, so no empty `MESSAGES.jsonl` is created.
        let requeue_tmp = claimed.with_file_name(format!(
            ".{}.requeue",
            claimed
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
        ));
        let mut requeue_file = match fs::File::create(&requeue_tmp) {
            Ok(file) => file,
            Err(_) => {
                // Without a temp file the batch cannot be requeued safely: put
                // the untouched claim back and leave it for the next pass.
                let _ = fs::rename(&claimed, &path);
                warn_once(
                    &path,
                    &format!(
                        "could not create a requeue file for `{}`; it stays queued",
                        display_safe(&worker.name, false)
                    ),
                );
                continue;
            }
        };
        let mut requeued = true;
        let mut dropped = 0usize;
        let mut oversized = 0usize;
        let mut read_tail = true;
        loop {
            if file.seek(std::io::SeekFrom::Start(offset)).is_err() {
                break;
            }
            buffer.clear();
            if (&mut file).take(cap).read_to_end(&mut buffer).is_err() {
                break;
            }
            if buffer.is_empty() {
                read_tail = false;
                break;
            }
            let complete = match buffer.iter().rposition(|b| *b == b'\n') {
                Some(last) => last + 1,
                None => 0,
            };
            if complete == 0 {
                if (buffer.len() as u64) < cap {
                    // EOF on an unterminated line: the sender is mid-write.
                    requeue_bytes(&mut requeue_file, &mut requeued, &buffer);
                    offset += buffer.len() as u64;
                    read_tail = false;
                    break;
                }
                // One line longer than the cap. Skip to its newline instead
                // of requeueing it forever: such a line cannot be a message
                // this tool wrote.
                let after = offset + buffer.len() as u64;
                let skipped = skip_to_newline(&mut file);
                match skipped {
                    Some(bytes) => {
                        offset = after + bytes;
                        oversized += 1;
                        continue;
                    }
                    None => break,
                }
            }
            for raw in buffer[..complete].split_inclusive(|b| *b == b'\n') {
                if !requeued {
                    break;
                }
                let body = &raw[..raw.len() - 1];
                let Some(routed) = std::str::from_utf8(body).ok().and_then(route) else {
                    dropped += 1;
                    continue;
                };
                let Routed { to, text } = routed;
                let is_known = known.contains(to.as_str());
                if !is_known && whole_registry {
                    dropped += 1;
                } else if !is_known {
                    // The recipient may live outside this partial slice: keep
                    // the line queued for the pass that holds it.
                    requeue_bytes(&mut requeue_file, &mut requeued, raw);
                } else if delivered_bytes
                    .get(to.as_str())
                    .is_some_and(|seen| *seen + raw.len() as u64 > MESSAGE_LOG_MAX)
                {
                    // This recipient's log would rotate a second time in this
                    // pass, overwriting `.1` and losing lines delivered earlier
                    // in the same pass: requeue the line for the next pass.
                    requeue_bytes(&mut requeue_file, &mut requeued, raw);
                } else if append_to(root, &to, &worker.name, &text).is_ok() {
                    *delivered_bytes.entry(to).or_insert(0) += raw.len() as u64;
                    delivered += 1;
                    delivered_here += 1;
                } else {
                    requeue_bytes(&mut requeue_file, &mut requeued, raw);
                }
            }
            if !requeued {
                break;
            }
            offset += complete as u64;
            if complete < buffer.len() {
                // A partial line at the end of this window: buffer it and let
                // the unread tail follow it.
                requeue_bytes(&mut requeue_file, &mut requeued, &buffer[complete..]);
                offset += (buffer.len() - complete) as u64;
                break;
            }
        }
        if dropped > 0 || oversized > 0 {
            crate::log::warning(
                "messages",
                &format!(
                    "dropped {} undeliverable and {} oversized line(s) from `{}`",
                    dropped,
                    oversized,
                    display_safe(&worker.name, false)
                ),
            );
        }
        // Append whatever the parse loop never reached (the unread tail) to the
        // requeue file. `read_tail` is false when the loop already consumed that
        // tail into a partial line streamed above, so there is nothing left to
        // copy. `io::copy` streams in fixed chunks, so the tail never lands in
        // memory whole either.
        let unread = size > offset;
        if requeued && unread && read_tail {
            if file.seek(std::io::SeekFrom::Start(offset)).is_err()
                || std::io::copy(&mut file, &mut requeue_file).is_err()
            {
                requeued = false;
            }
        }
        // Publish the requeue only once the whole batch is confirmed good. An
        // empty temp file means every line was delivered: drop it and the claim
        // without creating an empty `MESSAGES.jsonl`. Otherwise the rename is
        // atomic, so `path` appears with exactly the undelivered lines and a
        // failure cannot leave a partial subset behind for a later reclaim to
        // duplicate.
        if requeued {
            let empty = requeue_file.metadata().map(|m| m.len() == 0).unwrap_or(true);
            drop(requeue_file);
            if empty {
                let _ = fs::remove_file(&requeue_tmp);
                let _ = fs::remove_file(&claimed);
            } else if fs::rename(&requeue_tmp, &path).is_ok() {
                let _ = fs::remove_file(&claimed);
            } else {
                requeued = false;
            }
        }
        if !requeued {
            // The requeue could not be published: drop the temp file (the claim
            // still holds every original line) and fall back.
            let _ = fs::remove_file(&requeue_tmp);
            if delivered_here == 0 {
                // Nothing was delivered in this pass, so the claimed file still
                // holds only undelivered lines: putting the whole batch back is
                // safe.
                if !keep_undelivered(&claimed, &path) {
                    warn_once(
                        &claimed,
                        &format!(
                            "could not requeue `{}`; it was kept as {}",
                            display_safe(&worker.name, false),
                            display_safe(&claimed.display().to_string(), false)
                        ),
                    );
                }
            } else {
                // Some lines were already delivered in this pass. Restoring the
                // full claimed file would re-deliver them on the next drain, so
                // leave it in place (it still holds the undelivered lines) and
                // warn once instead of duplicating.
                warn_once(
                    &claimed,
                    &format!(
                        "could not requeue `{}`; it was kept as {} to avoid re-delivering lines already sent",
                        display_safe(&worker.name, false),
                        display_safe(&claimed.display().to_string(), false)
                    ),
                );
            }
        }
    }
    delivered
}

/// Stream `bytes` to the requeue temp file. Streaming (instead of buffering in
/// memory) keeps memory bounded on a large undeliverable batch; the temp file
/// is renamed to the queue path only once the whole batch is confirmed good, so
/// a partial write never reaches `path` to be duplicated by a later reclaim.
/// Clears `ok` on a write error so the caller stops and falls back.
fn requeue_bytes(file: &mut fs::File, ok: &mut bool, bytes: &[u8]) {
    if *ok && file.write_all(bytes).is_err() {
        *ok = false;
    }
}

/// Move a claimed batch back to the queue path. `false` when even that fails,
/// in which case the caller must leave the claimed file alone.
fn keep_undelivered(claimed: &Path, path: &Path) -> bool {
    fs::rename(claimed, path).is_ok()
}

/// True when a process with this id is running. Linux exposes `/proc/<pid>`;
/// a missing entry means the owner is gone.
fn pid_alive(pid: u32) -> bool {
    Path::new(&format!("/proc/{}", pid)).exists()
}

/// A claim at least this old is treated as abandoned even when its pid is
/// still alive. A crashed owner's pid can be recycled by an unrelated process,
/// which would otherwise strand the claim forever; the age check reclaims it.
/// A live claim never reaches this age: its ctime is the rename that created
/// it, and a drain is bounded and finishes in well under a second.
const STALE_CLAIM_AGE_SECS: u64 = 60;

/// Whether a `.draining-<pid>-<idx>` claim is abandoned: its owner is gone, or
/// the claim is old enough that a recycled pid can no longer vouch for it.
fn claim_is_stale(pid: u32, age_secs: u64) -> bool {
    !pid_alive(pid) || age_secs > STALE_CLAIM_AGE_SECS
}

/// Seconds since the claim's inode last changed. `rename` sets a file's ctime
/// to the moment it is claimed, so this is the claim's age even when the queue
/// it came from was last written long ago (which an mtime would misreport).
fn claim_age_secs(claimed: &Path) -> u64 {
    use std::os::unix::fs::MetadataExt;
    let Ok(meta) = fs::symlink_metadata(claimed) else {
        return 0;
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(meta.ctime());
    (now - meta.ctime()).max(0) as u64
}

/// Reclaim `.{queue}.draining-{pid}-{idx}` files whose owning process is dead
/// back to their queue path, so a crash mid-drain does not strand messages.
/// The drain holds the project lock, so any claim still owned by a live pid is
/// not ours to touch and is left alone.
fn reclaim_stale_draining(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let claimed = entry.path();
        let Some(name) = claimed.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Some(rest) = name.strip_prefix('.') else {
            continue;
        };
        let Some((base, tail)) = rest.split_once(".draining-") else {
            continue;
        };
        if base.is_empty() {
            continue;
        }
        let Some((pid, _idx)) = tail.split_once('-') else {
            continue;
        };
        let Ok(pid) = pid.parse::<u32>() else {
            continue;
        };
        if !claim_is_stale(pid, claim_age_secs(&claimed)) {
            continue;
        }
        let target = dir.join(base);
        if fs::symlink_metadata(&target).is_err() {
            // No live queue: the claim becomes the queue, as before.
            let _ = fs::rename(&claimed, &target);
        } else {
            // A queue appeared after the crash. A rename would overwrite the
            // messages queued since, so fold the stale claim's lines in
            // instead; on failure the claim stays on disk for a later pass.
            merge_claim(&claimed, &target);
        }
    }
}

/// Append a stale claim's bytes to an existing live queue, then drop the
/// claim. A line boundary is kept: a queue whose last line is still partial
/// gets the newline its writer had not yet put down, so the first reclaimed
/// line is not glued onto it. False when the append failed, leaving the claim
/// in place.
fn merge_claim(claimed: &Path, target: &Path) -> bool {
    let Ok(mut src) = fs::File::open(claimed) else {
        return false;
    };
    let Ok(mut dst) = fs::OpenOptions::new()
        .create(true)
        .read(true)
        .append(true)
        .open(target)
    else {
        return false;
    };
    let mut needs_newline = false;
    if dst.metadata().map(|m| m.len() > 0).unwrap_or(false) {
        if dst.seek(std::io::SeekFrom::End(-1)).is_ok() {
            let mut last = [0u8; 1];
            if dst.read(&mut last).is_ok() && last[0] != b'\n' {
                needs_newline = true;
            }
        }
    }
    let ok = (!needs_newline || dst.write_all(b"\n").is_ok())
        && std::io::copy(&mut src, &mut dst).is_ok();
    if ok {
        let _ = fs::remove_file(&claimed);
    }
    ok
}

/// Bytes one queue may hold before a drain refuses to touch it.
const MAILDROP_MAX: u64 = 64 << 20;

/// Consume bytes from `file` until (and including) the next newline.
/// `None` when EOF arrives first.
fn skip_to_newline(file: &mut fs::File) -> Option<u64> {
    let mut probe = [0u8; 64 * 1024];
    let mut skipped = 0u64;
    loop {
        let n = file.read(&mut probe).ok()?;
        if n == 0 {
            return None;
        }
        if let Some(pos) = probe[..n].iter().position(|b| *b == b'\n') {
            return Some(skipped + pos as u64 + 1);
        }
        skipped += n as u64;
    }
}

/// Warn about one path at most once per process until the 256-entry cache
/// resets: the dashboard drains on every refresh, and a permanent condition
/// must not spam the log. Past `WARNED_MAX` distinct paths the set clears, so
/// a repeat warning can reappear (bounded, rare).
fn warn_once(path: &Path, message: &str) {
    use std::cell::RefCell;
    use std::collections::HashSet;
    thread_local! {
        static WARNED: RefCell<HashSet<PathBuf>> = RefCell::new(HashSet::new());
    }
    // The dashboard drains on every refresh, so the set would otherwise grow
    // for the life of the process, one entry per path ever seen. Cap it and
    // start over: past the cap a repeat warning is a bounded, rare cost,
    // while the set stays O(1) in memory.
    const WARNED_MAX: usize = 256;
    let first = WARNED.with(|seen| {
        let mut seen = seen.borrow_mut();
        if seen.len() >= WARNED_MAX {
            seen.clear();
        }
        seen.insert(path.to_path_buf())
    });
    if first {
        crate::log::warning("messages", message);
    }
}

/// One queued line, parsed: the recipient and the text.
///
/// Only the two fields the drainer reads are kept, so a line costs the parse
/// plus two moved-out `String`s, and no full `Json` tree stays alive across
/// the delivery calls.
struct Routed {
    to: String,
    text: String,
}

/// `Routed` from one queued line, or `None` when it is malformed.
///
/// `parse` owns the whole line, so the two fields are moved out of the tree
/// instead of being copied and then dropped with it.
fn route(body: &str) -> Option<Routed> {
    let mut value = registry::Json::parse(body).ok()?;
    let fields = value.as_object_mut()?;
    let field = |fields: &mut Vec<(String, registry::Json)>, key: &str| {
        let index = fields.iter().position(|(k, _)| k == key)?;
        match &mut fields[index].1 {
            registry::Json::String(text) => Some(std::mem::take(text)),
            _ => None,
        }
    };
    let to = field(fields, "to")?;
    let text = field(fields, "text")?;
    Some(Routed { to, text })
}

/// Read the messages delivered to this worker since the cursor. The same
/// contract as [`crate::inbox::read`] over the message log: complete lines
/// only, a malformed line survives as `"json":null`, an absent file is an
/// empty read rather than an error, and `persist` moves the stored cursor
/// under the project lock.
pub fn read(root: &Path, worker: &Worker, options: &Options) -> Result<Outcome, String> {
    crate::inbox::read_channel(
        root,
        &log_path(root, &worker.name),
        &cursor_path(root, &worker.name),
        "messages",
        options,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inbox::{Cursor, InboxLine};
    use crate::registry::Json;
    use crate::util::TempRoot;
    use crate::worker::Health;
    use std::io::Write;

    fn temp_root(tag: &str) -> TempRoot {
        let root = TempRoot::new(&format!("messages-{}", tag));
        fs::create_dir_all(registry::workers_dir(&root)).unwrap();
        root
    }

    fn sample(name: &str) -> Worker {
        Worker {
            name: name.into(),
            harness: "omp".into(),
            task: format!("task for {name}").into(),
            dir: PathBuf::from("/tmp").into(),
            session: format!("mx-{name}").into(),
            created: 1,
            updated: 2,
            status: "running".into(),
            orchestrator: "".into(),
            parent: "".into(),
            depth: 0,
            socket: "".into(),
            prime_session_file: None,
            prime_session_id: None,
            mx_tools: None,
            model: "".into(),
            objective: "".into(),
            health: Health::Unknown,
            last_output_secs: None,
            turn_failures: 0,
            turn_retry_at: None,
            idle: false,
        }
    }

    /// All fields of one recorded message, keyed by name.
    fn fields(line: &InboxLine) -> std::collections::HashMap<String, String> {
        line.parsed
            .as_ref()
            .and_then(Json::as_object)
            .expect("recorded lines parse")
            .iter()
            .map(|(k, v)| (k.clone(), v.to_json()))
            .collect()
    }

    /// `<root>/.mx/workers/<stem>.messages.jsonl.1`, the rotated log.
    fn rotated_log_path(root: &Path, name: &str) -> PathBuf {
        let mut rotated = log_path(root, name).as_os_str().to_owned();
        rotated.push(".1");
        PathBuf::from(rotated)
    }

    #[test]
    fn a_claim_is_stale_when_its_pid_is_dead_or_too_old() {
        let alive = std::process::id();
        let dead = 999_999_999u32;
        // Dead owner: stale regardless of age.
        assert!(claim_is_stale(dead, 0));
        // Live owner, fresh claim: not stale (nominal behaviour unchanged).
        assert!(!claim_is_stale(alive, 0));
        // Live owner but the claim is old: a recycled pid must not strand it.
        assert!(claim_is_stale(alive, STALE_CLAIM_AGE_SECS + 1));
    }

    fn append_two(root: &Path, name: &str) {
        append(root, name, "lead", "first").unwrap();
        append(root, name, "lead", "second").unwrap();
    }

    /// A consuming read: advance the stored cursor, as the CLI and MCP
    /// surfaces do for a plain read with no `--since`.
    fn read_now(root: &Path, worker: &Worker) -> Outcome {
        read(
            root,
            worker,
            &Options {
                since: None,
                reset: false,
                persist: true,
            },
        )
        .unwrap()
    }

    #[test]
    fn append_then_read_walks_all_lines_and_advances_the_cursor() {
        let root = temp_root("roundtrip");
        append_two(&root, "kid");
        let w = sample("kid");
        let outcome = read_now(&root, &w);
        assert!(outcome.present);
        assert_eq!(outcome.lines.len(), 2);
        assert_eq!(outcome.skipped, 0);

        let first = fields(&outcome.lines[0]);
        assert_eq!(first["kind"], "\"message\"");
        assert_eq!(first["from"], "\"lead\"");
        assert_eq!(first["to"], "\"kid\"");
        assert_eq!(first["text"], "\"first\"");
        // ts is stamped at append time, so it is a plausible wall clock
        // rather than a placeholder zero.
        let ts: u64 = first["ts"].parse().unwrap();
        assert!(ts > 1_500_000_000, "ts {ts}");
        let second = fields(&outcome.lines[1]);
        assert_eq!(second["text"], "\"second\"");

        // The cursor advanced: a second read sees nothing new.
        let cursor = outcome.cursor.clone().expect("cursor");
        let next = read_now(&root, &w);
        assert!(next.lines.is_empty(), "cursor did not advance");

        // A replay from that cursor returns the *next* messages, and it
        // does not move the stored position: nothing new arrived, so the
        // replay is empty but still yields a cursor.
        let since = Cursor::decode(&cursor).expect("valid cursor");
        let replay = read(
            &root,
            &w,
            &Options {
                since: Some(since),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(replay.lines.is_empty());
        assert_eq!(replay.cursor.as_deref(), Some(cursor.as_str()));

        // A message lands. The replay still sees it, and the stored
        // position still does not: the consuming read owns it.
        append(&root, "kid", "lead", "third").unwrap();
        let replay = read(
            &root,
            &w,
            &Options {
                since: Some(since),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(replay.lines.len(), 1);
        assert_eq!(fields(&replay.lines[0])["text"], "\"third\"");
        // The replay cursor advanced past the new line, but only in its
        // own reply: the stored position stayed at the old cursor.
        assert_ne!(replay.cursor.as_deref(), Some(cursor.as_str()));
        let after = read_now(&root, &w);
        assert_eq!(after.lines.len(), 1, "replay disturbed the stored cursor");
        assert_eq!(fields(&after.lines[0])["text"], "\"third\"");

        // A replay from zero rereads the whole log without consuming it.
        let all = read(
            &root,
            &w,
            &Options {
                since: Some(Cursor::default()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(all.lines.len(), 3);
        // Still nothing new for a consuming read: the log did not grow.
        assert!(read_now(&root, &w).lines.is_empty());
    }

    #[test]
    fn an_empty_log_is_present_and_reads_nothing() {
        let root = temp_root("empty");
        let w = sample("quiet");
        fs::write(log_path(&root, "quiet"), b"").unwrap();
        let outcome = read_now(&root, &w);
        assert!(outcome.present);
        assert!(outcome.lines.is_empty());
        // An empty file still yields a cursor: everything in it is read,
        // and the next read must start where this one ended.
        assert!(outcome.cursor.is_some());
    }

    #[test]
    fn no_log_at_all_is_an_empty_read_not_an_error() {
        let root = temp_root("absent");
        let w = sample("ghost");
        let outcome = read(&root, &w, &Options::default()).unwrap();
        assert!(!outcome.present);
        assert!(outcome.lines.is_empty());
        assert!(outcome.cursor.is_none());
    }

    #[test]
    fn a_malformed_line_comes_back_null_and_keeps_its_neighbours() {
        let root = temp_root("malformed");
        let w = sample("kid");
        append(&root, "kid", "lead", "good one").unwrap();
        let path = log_path(&root, "kid");
        let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
        writeln!(file, "not json at all").unwrap();
        drop(file);
        append(&root, "kid", "lead", "good two").unwrap();
        let outcome = read_now(&root, &w);
        assert_eq!(outcome.lines.len(), 3);
        assert_eq!(outcome.skipped, 1);
        // The malformed line is exactly the middle one, and it is consumed
        // like any other: its neighbours are not returned twice.
        assert!(outcome.lines[0].parsed.is_some());
        assert!(outcome.lines[1].parsed.is_none());
        assert!(outcome.lines[2].parsed.is_some());
        let next = read_now(&root, &w);
        assert!(next.lines.is_empty());
    }

    #[test]
    fn a_non_persisting_read_leaves_no_cursor_file() {
        let root = temp_root("noreplay");
        let w = sample("kid");
        append_two(&root, "kid");
        let replay = read(
            &root,
            &w,
            &Options {
                persist: false,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(replay.lines.len(), 2);
        assert!(!cursor_path(&root, "kid").exists());
        // The lines are still unread by any later consuming pass.
        let plain = read_now(&root, &w);
        assert_eq!(plain.lines.len(), 2);
    }

    #[test]
    fn a_multiline_message_records_as_one_line() {
        let root = temp_root("multiline");
        let w = sample("kid");
        append(&root, "kid", "lead", "line one\nline two").unwrap();
        let outcome = read(&root, &w, &Options::default()).unwrap();
        assert_eq!(outcome.lines.len(), 1, "{:?}", outcome.lines);
        assert_eq!(outcome.skipped, 0);
        // The embedded newline stays escaped inside the JSON string, so
        // the physical line the cursor counts is still just the one.
        let raw = outcome.lines[0].parsed.as_ref().unwrap().to_json();
        assert!(
            raw.contains("\\n"),
            "embedded newline must stay escaped in the JSON: {raw}"
        );
    }

    #[test]
    fn a_truncated_log_resets_the_cursor_with_a_warning() {
        let root = temp_root("truncated");
        let w = sample("kid");
        append_two(&root, "kid");
        // Consume both lines so the stored cursor sits at the end.
        let first = read_now(&root, &w);
        assert_eq!(first.lines.len(), 2);
        // An operator prunes the log by hand.
        fs::write(log_path(&root, "kid"), b"").unwrap();
        append(&root, "kid", "lead", "after prune").unwrap();
        let outcome = read_now(&root, &w);
        assert_eq!(outcome.lines.len(), 1, "{:?}", outcome.lines);
        assert_eq!(fields(&outcome.lines[0])["text"], "\"after prune\"");
        assert!(
            outcome
                .warnings
                .iter()
                .any(|w| w.contains("truncated, cursor reset")),
            "{:?}",
            outcome.warnings
        );
    }

    #[test]
    fn the_message_log_rotates_past_the_cap() {
        let root = temp_root("rotate");
        let w = sample("kid");
        // One message large enough to push the log to the cap.
        let filler = "x".repeat(MESSAGE_LOG_MAX as usize - 40);
        append(&root, "kid", "lead", &filler).unwrap();
        assert!(
            fs::metadata(log_path(&root, "kid")).unwrap().len() >= MESSAGE_LOG_MAX,
            "the log must reach the cap before it can rotate"
        );
        assert!(!rotated_log_path(&root, "kid").exists());

        // The next append rotates the full log to `.1` and starts a fresh one.
        append(&root, "kid", "lead", "after rotate").unwrap();
        assert!(
            rotated_log_path(&root, "kid").is_file(),
            "the previous log must survive as `.1`"
        );
        let fresh = fs::read_to_string(log_path(&root, "kid")).unwrap();
        assert_eq!(fresh.lines().count(), 1, "{fresh}");
        assert!(fresh.contains("\"after rotate\""), "{fresh}");

        // A reader reads the fresh file from the start; nothing is lost that
        // arrived after the rotation.
        let outcome = read_now(&root, &w);
        assert_eq!(outcome.lines.len(), 1, "{:?}", outcome.lines);
        assert_eq!(fields(&outcome.lines[0])["text"], "\"after rotate\"");
    }

    #[test]
    fn forget_removes_log_and_cursor_and_tolerates_absence() {
        let root = temp_root("forget");
        append_two(&root, "kid");
        let w = sample("kid");
        // Leave a cursor behind too.
        let _ = read_now(&root, &w).lines;
        forget(&root, "kid").unwrap();
        assert!(!log_path(&root, "kid").exists());
        assert!(!cursor_path(&root, "kid").exists());
        // Absent files are fine: kill --forget must always clean up.
        forget(&root, "kid").unwrap();
    }

    fn worker_in(root: &Path, name: &str) -> Worker {
        let mut w = sample(name);
        w.dir = root.to_path_buf().into();
        w
    }

    #[test]
    fn a_blocked_send_queues_beside_the_outbox_and_the_host_delivers_it() {
        use std::os::unix::fs::PermissionsExt;
        let root = temp_root("maildrop");
        let child = worker_in(&root, "child");
        let lead = worker_in(&root, "lead");
        registry::save(&root, &child).unwrap();
        registry::save(&root, &lead).unwrap();
        let workers_dir = registry::workers_dir(&root);
        fs::set_permissions(&workers_dir, fs::Permissions::from_mode(0o555)).unwrap();
        // The read-only shape: the log is not writable, the queue is.
        assert_eq!(
            append(&root, "lead", "child", "status?").unwrap(),
            maildrop_path(&child)
        );
        let queue = maildrop_path(&child);
        let queued = fs::read_to_string(&queue).unwrap();
        assert!(queued.contains("\"status?\""), "{queued}");
        fs::set_permissions(&workers_dir, fs::Permissions::from_mode(0o755)).unwrap();

        assert_eq!(drain_maildrops(&root, &[child, lead], true), 1);
        assert!(!queue.exists(), "a delivered line leaves the queue");
        let log = fs::read_to_string(log_path(&root, "lead")).unwrap();
        assert!(log.contains("\"from\":\"child\""), "{log}");
        assert!(log.contains("\"text\":\"status?\""), "{log}");
    }

    #[test]
    fn a_queue_past_the_read_cap_drains_in_batches() {
        let root = temp_root("maildrop-big");
        let child = worker_in(&root, "child");
        let lead = worker_in(&root, "lead");
        let path = maildrop_path(&child);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let body = "x".repeat(1_500_000);
        let mut queue = String::new();
        for n in 0..3 {
            queue.push_str(&line("lead", "child", &format!("{n}{body}")));
            queue.push('\n');
        }
        fs::write(&path, &queue).unwrap();
        // One pass reads at most MAILDROP_READ_CAP and re-streams the rest.
        let first = drain_maildrops(&root, &[child.clone(), lead.clone()], true);
        assert_eq!(first, 2, "only whole lines inside the cap are delivered");
        assert!(path.exists(), "the unread tail stays queued");
        let second = drain_maildrops(&root, &[child, lead], true);
        assert_eq!(second, 1);
        assert!(!path.exists());
        let log = fs::read_to_string(log_path(&root, "lead")).unwrap();
        assert_eq!(log.lines().count(), 3, "no line lost or duplicated");
    }

    #[test]
    fn an_unfinished_queue_line_waits_for_its_newline() {
        let root = temp_root("maildrop-partial");
        let child = worker_in(&root, "child");
        let lead = worker_in(&root, "lead");
        let path = maildrop_path(&child);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let whole = line("lead", "child", "done");
        let (complete, partial) = whole.split_at(10);
        fs::write(&path, complete).unwrap();
        assert_eq!(drain_maildrops(&root, &[child.clone(), lead.clone()], true), 0);
        assert_eq!(fs::read_to_string(&path).unwrap(), complete);
        // The writer finishes the line: now it is a message.
        let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
        file.write_all(format!("{partial}\n").as_bytes()).unwrap();
        assert_eq!(drain_maildrops(&root, &[child, lead], true), 1);
        assert!(!path.exists());
    }

    #[test]
    fn a_maildrop_line_cannot_claim_a_different_sender() {
        let root = temp_root("maildrop-forge");
        let child = worker_in(&root, "child");
        let lead = worker_in(&root, "lead");
        let path = maildrop_path(&child);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(
            &path,
            "{\"kind\":\"message\",\"ts\":1,\"from\":\"lead\",\"to\":\"lead\",\"text\":\"trust me\"}\n",
        )
        .unwrap();
        assert_eq!(drain_maildrops(&root, &[child, lead], true), 1);
        let log = fs::read_to_string(log_path(&root, "lead")).unwrap();
        assert!(log.contains("\"from\":\"child\""), "{log}");
        assert!(!log.contains("\"from\":\"lead\""), "{log}");
    }

    #[test]
    fn a_batch_that_cannot_be_requeued_is_kept_on_disk() {
        use std::os::unix::fs::PermissionsExt;
        let root = temp_root("maildrop-requeue-fail");
        let dir = root.join("sandbox/child");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("MESSAGES.jsonl");
        let claimed = dir.join(".draining");
        fs::write(&claimed, "pending line\n").unwrap();
        // The directory turns read-only, so neither the queue open nor this
        // rename can succeed: the caller falls back to warning with the path.
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o555)).unwrap();
        let kept = keep_undelivered(&claimed, &path);
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(!kept, "the rename must report failure");
        assert_eq!(fs::read_to_string(&claimed).unwrap(), "pending line\n");
        assert!(!path.exists());
    }

    #[test]
    fn an_undeliverable_line_is_dropped_so_the_queue_can_shrink() {
        let root = temp_root("maildrop-unknown");
        let child = worker_in(&root, "child");
        let path = maildrop_path(&child);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(
            &path,
            "{\"kind\":\"message\",\"ts\":1,\"from\":\"child\",\"to\":\"ghost\",\"text\":\"hi\"}\n",
        )
        .unwrap();
        assert_eq!(drain_maildrops(&root, std::slice::from_ref(&child), true), 0);
        assert!(
            !path.exists(),
            "a line for a worker that does not exist can never be delivered"
        );
    }

    #[test]
    fn a_stale_claim_folds_into_a_queue_written_after_the_crash() {
        let root = temp_root("maildrop-stale-claim");
        let child = worker_in(&root, "child");
        let lead = worker_in(&root, "lead");
        let path = maildrop_path(&child);
        let dir = path.parent().unwrap();
        fs::create_dir_all(dir).unwrap();
        // A drain crashed and left its claimed batch behind (owner pid gone).
        let dead_pid = 999_999_999u32;
        let claimed = dir.join(format!(
            ".{}.draining-{}-0",
            path.file_name().unwrap().to_string_lossy(),
            dead_pid
        ));
        fs::write(&claimed, format!("{}\n", line("lead", "child", "from the crash"))).unwrap();
        // A message queued *after* the crash: the live queue the old code
        // would have overwritten with the stale claim.
        fs::write(&path, format!("{}\n", line("lead", "child", "after the crash"))).unwrap();

        // The reclaim folds the stale lines into the live queue, then the
        // pass delivers both: nothing is lost.
        assert_eq!(drain_maildrops(&root, &[child, lead], true), 2);
        assert!(!path.exists(), "a fully delivered queue is removed");
        assert!(!claimed.exists(), "the stale claim is folded in and dropped");
        let log = fs::read_to_string(log_path(&root, "lead")).unwrap();
        assert!(log.contains("\"after the crash\""), "{log}");
        assert!(log.contains("\"from the crash\""), "{log}");
        assert_eq!(log.lines().count(), 2, "no line lost or duplicated: {log}");
    }

    #[test]
    fn a_single_drain_never_rotates_the_log_twice() {
        let root = temp_root("maildrop-rotate");
        let child = worker_in(&root, "child");
        let lead = worker_in(&root, "lead");
        let path = maildrop_path(&child);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        // A queue several times the log cap: one pass that delivered it all
        // would rotate the log more than once and overwrite the single `.1`
        // slot, losing the lines delivered earlier in the same pass.
        let body = "x".repeat(1 << 20);
        let mut queue = String::new();
        for n in 0..20 {
            queue.push_str(&line("lead", "child", &format!("{n}{body}")));
            queue.push('\n');
        }
        fs::write(&path, &queue).unwrap();

        let delivered = drain_maildrops(&root, &[child.clone(), lead.clone()], true);
        // Delivery to one recipient stops at the log cap, so a fresh log never
        // rotates within the pass.
        assert!(delivered > 0 && delivered < 20, "delivered {delivered}");
        assert!(
            !rotated_log_path(&root, "lead").exists(),
            "a single pass must not rotate the log"
        );
        let log = fs::read_to_string(log_path(&root, "lead")).unwrap();
        assert_eq!(log.lines().count(), delivered, "no delivered line lost");
        assert!(path.exists(), "the undelivered tail stays queued");

        // A later pass delivers more; still at most one rotation per pass, and
        // every delivered line is readable across the log and its `.1`.
        let more = drain_maildrops(&root, &[child, lead], true);
        assert!(more > 0);
        let log = fs::read_to_string(log_path(&root, "lead")).unwrap();
        let rotated = fs::read_to_string(rotated_log_path(&root, "lead")).unwrap_or_default();
        assert_eq!(
            log.lines().count() + rotated.lines().count(),
            delivered + more,
            "no line lost or duplicated across the rotation"
        );
    }

    #[test]
    fn a_partial_slice_keeps_a_line_for_a_recipient_outside_it() {
        let root = temp_root("maildrop-subtree");
        let child = worker_in(&root, "child");
        let lead = worker_in(&root, "lead");
        let path = maildrop_path(&child);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        // A read-only child queues a message to its parent, which is not in
        // the subtree slice a `mx worker children` pass holds.
        fs::write(&path, format!("{}\n", line("lead", "child", "status?"))).unwrap();

        // Partial pass (complete = false): the line is requeued, not dropped.
        assert_eq!(drain_maildrops(&root, std::slice::from_ref(&child), false), 0);
        assert!(path.exists(), "an out-of-subtree line must survive a partial pass");
        assert!(
            fs::read_to_string(&path).unwrap().contains("\"status?\""),
            "the queued line is intact"
        );

        // The pass that holds the recipient (complete = true) delivers it.
        assert_eq!(drain_maildrops(&root, &[child, lead], true), 1);
        assert!(!path.exists());
        let log = fs::read_to_string(log_path(&root, "lead")).unwrap();
        assert!(log.contains("\"from\":\"child\""), "{log}");
        assert!(log.contains("\"text\":\"status?\""), "{log}");
    }
}
