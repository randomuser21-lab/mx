//! Draining worker-controlled outbound queues into the recipients' logs.
//!
//! A worker that cannot write the shared workers directory queues each message
//! beside its own OUTBOX (`MESSAGES.jsonl`); the host moves each line into the
//! recipient's log and removes the queue. The queue is worker-controlled, so the
//! sender is taken from the record that owns the queue, never from the line.

use crate::inbox::refuse_symlinked_sandbox_dir;
use crate::messages::append::append_to;
use crate::messages::paths::{maildrop_path_into, MAILDROP_FILE};
use crate::messages::reclaim::{
    publish_claim, reclaim_stale_draining, skip_to_newline, warn_once_loss, MAILDROP_MAX,
};
use crate::messages::route::{route, warn_once, Routed};
use crate::registry::{self, Worker};
use crate::util::{display_safe, random_id, O_NOFOLLOW, O_NONBLOCK};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{Read, Seek, Write};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};

/// Bytes one drain pass reads from a queue before re-streaming the rest.
const MAILDROP_READ_CAP: usize = 4 << 20;

/// Deliver every queued message whose sender and recipient are known workers.
///
/// The queue is worker-controlled, so the sender is taken from the record
/// that owns the queue, never from the line: a worker cannot forge
/// a message from another name.
///
/// Known limit, stated because the code does not close it: the claim is removed
/// only once the whole batch has been delivered, and no per-line progress is
/// persisted. A drain killed (SIGKILL, Ctrl-C) between delivering a line and
/// dropping its claim therefore leaves a claim that still holds lines already
/// delivered; `reclaim_stale_draining` folds that claim back into the queue and
/// the next pass delivers those lines again. The failure paths below prefer loss
/// to duplication for exactly this reason (see `recover_after_failed_publish`),
/// but a kill cannot run them. Closing the window needs a journalled delivered
/// offset, which this format does not have.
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
pub(crate) fn drain_maildrops(root: &Path, workers: &[Worker], complete: bool) -> usize {
    let mut delivered = 0;
    let mut recipients = Recipients::new(root, workers, complete);
    // One scratch buffer refilled per worker: the common case (no queue) only
    // needs the path for the existence check, so the pass allocates no fresh
    // `PathBuf` per worker.
    let mut path = PathBuf::new();
    for (index, worker) in workers.iter().enumerate() {
        maildrop_path_into(worker, &mut path);
        // The queue is checked before the lock: an empty queue is the steady
        // state, and taking the registry lock first cost an open, a
        // `canonicalize`, a `flock` and a close per worker per pass - on the
        // dashboard's 2 s path, contending with every concurrent spawn, kill
        // and save for a queue that does not exist.
        if !queue_exists(root, &path, workers.len()) {
            continue;
        }
        // Two hosts (dashboard plus a CLI) must not deliver the same line
        // twice, so the lock is taken per worker rather than held across the
        // whole sweep: a slow multi-worker drain must not block a concurrent
        // spawn/kill/list/save for up to 10 s. A read-only caller cannot take
        // the lock, and has no queue of its own to drain, so it skips.
        //
        // It is held to the end of this iteration: from the checks below to the
        // publication of the undelivered lines.
        let Ok(_lock) = registry::lock(root) else {
            continue;
        };
        if !queue_is_deliverable(root, &path, workers.len()) {
            continue;
        }
        let Some(claim) = claim_queue(&path, &worker.name, index) else {
            continue;
        };
        let Some(mut batch) = Batch::new(&path, &worker.name, claim) else {
            continue;
        };
        batch.deliver_lines(&mut recipients);
        batch.warn_dropped();
        batch.keep_unread_tail();
        delivered += batch.delivered;
        batch.publish_undelivered();
    }
    delivered
}

/// Whether there is a queue at `path`, after folding back a claim that a
/// killed drain left without one. Called without the registry lock.
fn queue_exists(root: &Path, path: &Path, workers: usize) -> bool {
    if fs::symlink_metadata(path).is_ok() {
        return true;
    }
    // No live queue is not the same as nothing to do. A drain killed
    // between its claim rename and its publication leaves a
    // `.<queue>.draining-<pid>-<idx>` file holding undelivered lines;
    // when the worker has stopped writing, nothing ever recreates the
    // queue, so that claim used to stay stranded for good with no
    // word about it. Reclaim it here too - on a budget: this pass runs
    // over every worker every 2 s, so the walk is paid for with one
    // `stat` of the sandbox directory and only when that directory
    // changed (see `reclaim_when_dir_changed`).
    if let Some(dir) = path.parent() {
        reclaim_when_dir_changed(root, dir, workers);
    }
    // A reclaim may just have published the claim at the queue path:
    // deliver it in this pass rather than waiting for the next one.
    fs::symlink_metadata(path).is_ok()
}

/// Whether the queue at `path` may be claimed: a regular file of a bounded
/// size, in a real directory. The caller holds the registry lock.
fn queue_is_deliverable(root: &Path, path: &Path, workers: usize) -> bool {
    // Re-stat under the lock: another drainer may have claimed the queue
    // since the check that was made without it.
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    if !meta.file_type().is_file() {
        // MSG-01: a persistent non-regular queue (a planted symlink, a
        // directory) would otherwise be skipped on every pass with no
        // trace. The queue is left exactly as found; warn once.
        warn_once_loss(
            path,
            "queue-not-regular",
            &format!(
                "queue {} is not a regular file; it is left in place undelivered",
                display_safe(&path.display().to_string(), false)
            ),
        );
        return false;
    }
    // Every file below is created or renamed beside the queue, so a
    // directory link would move those writes out of the sandbox.
    if let Err(why) = refuse_symlinked_sandbox_dir(path) {
        warn_once_loss(
            path,
            "sandbox-symlink",
            &format!(
                "queue {} is left in place undelivered: {why}",
                display_safe(&path.display().to_string(), false)
            ),
        );
        return false;
    }
    // A crash mid-drain leaves the claimed `.<queue>.draining-<pid>-<idx>`
    // file behind with no live owner; the lines in it would never be
    // delivered. Under the lock no other drainer is live, so reclaim any
    // stale claim back to the queue path before reading it. The walk is
    // skipped unless the sandbox directory changed since the last one, so a
    // live queue does not buy a `read_dir` per worker per pass either.
    if let Some(dir) = path.parent() {
        reclaim_when_dir_changed(root, dir, workers);
    }
    // Re-stat: the reclaim above may have just folded a stale claim into
    // this queue, and the length decides whether it is deliverable. The
    // `stat` from before the reclaim is stale by construction.
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    if meta.len() > MAILDROP_MAX {
        warn_once(
            path,
            "queue-past-limit",
            &format!(
                "ignoring {} ({} bytes): past the {} byte maildrop limit",
                display_safe(&path.display().to_string(), false),
                meta.len(),
                MAILDROP_MAX
            ),
        );
        return false;
    }
    true
}

/// A queue renamed out of the sender's way, opened for reading.
struct Claim {
    path: PathBuf,
    file: fs::File,
    size: u64,
}

/// Claim the queue with a rename: the sender opens the path afresh for
/// every line, so anything it appends after this point lands in a new
/// file and is left for the next drain. Reading and then rewriting the
/// shared path instead lost any line appended in between.
///
/// `None` leaves the lines on disk, at the queue path when that is possible.
fn claim_queue(path: &Path, name: &str, index: usize) -> Option<Claim> {
    let claimed = path.with_file_name(format!(
        ".{}.draining-{}-{}",
        path.file_name()
            .map_or_default(|n| n.to_string_lossy().into_owned()),
        std::process::id(),
        index
    ));
    // A claim left at this exact name by an earlier pass of this process
    // (a fold-back that failed, e.g. on a read-only sandbox) must not be
    // destroyed by the rename below: `reclaim_stale_draining` will not
    // touch it while our own pid is alive and it is younger than the stale
    // age, so nobody else can rescue it. Fold it into the queue first -- its
    // lines predate this batch -- and skip the pass when that fails.
    if fs::symlink_metadata(&claimed).is_ok() && !publish_claim(&claimed, path) {
        warn_once_loss(
            &claimed,
            "claim-clobber",
            &format!(
                "a previous claim for `{}` would be overwritten and could not be folded back; this pass is skipped",
                display_safe(name, false)
            ),
        );
        return None;
    }
    if fs::rename(path, &claimed).is_err() {
        // A persistent failure (a read-only directory) would otherwise
        // strand the queue forever with no trace: warn once per path.
        warn_once(
            path,
            "claim-failed",
            &format!(
                "could not claim `{}` for draining; it stays queued",
                display_safe(&path.display().to_string(), false)
            ),
        );
        return None;
    }
    // The worker can still swap the claim for a link or a FIFO.
    let Ok(file) = fs::OpenOptions::new()
        .read(true)
        .custom_flags(O_NOFOLLOW | O_NONBLOCK)
        .open(&claimed)
    else {
        let _ = keep_undelivered(&claimed, path);
        warn_once(
            path,
            "claim-open",
            &format!(
                "could not open claimed queue `{}`; it stays queued",
                display_safe(&path.display().to_string(), false)
            ),
        );
        return None;
    };
    let Ok(meta) = file.metadata() else {
        let _ = keep_undelivered(&claimed, path);
        warn_once(
            path,
            "claim-stat",
            &format!(
                "could not stat claimed queue `{}`; it stays queued",
                display_safe(&path.display().to_string(), false)
            ),
        );
        return None;
    };
    if !meta.file_type().is_file() {
        // MSG-01: put the claim back, but say so once — the batch
        // cannot be delivered in this shape.
        let _ = keep_undelivered(&claimed, path);
        warn_once_loss(
            path,
            "claim-not-regular",
            &format!(
                "claimed queue for `{}` is not a regular file; it stays queued undelivered",
                display_safe(name, false)
            ),
        );
        return None;
    }
    Some(Claim {
        path: claimed,
        file,
        size: meta.len(),
    })
}

/// What becomes of one queued line.
enum Fate {
    Delivered,
    /// It can never be delivered.
    Dropped,
    /// It stays queued for a later pass.
    Requeued,
}

/// The recipients of one drain pass, over every queue it reads.
struct Recipients<'a> {
    root: &'a Path,
    workers: &'a [Worker],
    /// Whether `workers` is the whole registry.
    whole_registry: bool,
    /// Recipient names never change during a drain: build the lookup set on
    /// first queued line so a pass with no maildrops (the steady state) does
    /// not allocate it at all.
    known: Option<HashSet<&'a str>>,
    /// Resolved on the first line for an unlisted recipient.
    records: Option<PathBuf>,
    /// Bytes delivered to each recipient so far this pass. A single pass can
    /// read up to `MAILDROP_MAX` (64 MiB) from one queue, but the log rotates to
    /// a single `.1` slot at `MESSAGE_LOG_MAX` (8 MiB): delivering more than the
    /// cap to one recipient in one pass would rotate twice and overwrite the
    /// earlier lines. Stop at the cap and requeue the rest for the next pass.
    delivered_bytes: HashMap<String, u64>,
}

impl<'a> Recipients<'a> {
    fn new(root: &'a Path, workers: &'a [Worker], whole_registry: bool) -> Recipients<'a> {
        Recipients {
            root,
            workers,
            whole_registry,
            known: None,
            records: None,
            delivered_bytes: HashMap::new(),
        }
    }

    /// The list was read before the lock, and leaves out a record
    /// that did not parse: only a record file that is really gone
    /// makes the line undeliverable.
    fn is_known(&mut self, to: &str) -> bool {
        let workers = self.workers;
        let known = self
            .known
            .get_or_insert_with(|| workers.iter().map(|w| w.name.as_ref()).collect());
        known.contains(to)
            || (self.whole_registry
                && registry::may_have_record(
                    self.records
                        .get_or_insert_with(|| registry::workers_dir(self.root)),
                    &registry::file_stem(to),
                ))
    }

    /// Write one queued line, without its newline, into its recipient's log.
    fn deliver(&mut self, sender: &str, body: &[u8]) -> Fate {
        let Some(Routed { to, text }) = std::str::from_utf8(body).ok().and_then(route) else {
            return Fate::Dropped;
        };
        if !self.is_known(&to) {
            // The recipient may live outside a partial slice: keep
            // the line queued for the pass that holds it.
            return if self.whole_registry {
                Fate::Dropped
            } else {
                Fate::Requeued
            };
        }
        // Budget the bytes this line will actually occupy in the
        // log, not the bytes it occupies in the queue. The queued
        // line carries only `to` and `text`; the recorded one
        // (`messages::line`) adds `kind`, `ts` and `from`, up to ~3x
        // longer. Counting the queued line under-counted the rotation budget
        // by the same factor and let one pass rotate a recipient's
        // log twice, overwriting `.1` and losing the earlier lines.
        let written =
            u64::try_from(crate::messages::line(&to, sender, &text).len()).unwrap_or(u64::MAX) + 1;
        if self
            .delivered_bytes
            .get(to.as_str())
            .is_some_and(|seen| *seen + written > crate::messages::append::MESSAGE_LOG_MAX)
        {
            // This recipient's log would rotate a second time in
            // this pass, overwriting `.1` and losing lines
            // delivered earlier in the same pass: requeue the line
            // for the next pass.
            return Fate::Requeued;
        }
        if append_to(self.root, &to, sender, &text).is_err() {
            return Fate::Requeued;
        }
        *self.delivered_bytes.entry(to).or_insert(0) += written;
        Fate::Delivered
    }
}

/// One claimed queue on its way into the recipients' logs.
struct Batch<'a> {
    /// The queue path, where the undelivered lines go back.
    path: &'a Path,
    sender: &'a str,
    claim: Claim,
    /// How far into the claim the lines have been dealt with.
    offset: u64,
    /// Whether what follows `offset` is still to be copied to the requeue file.
    read_tail: bool,
    requeue_tmp: PathBuf,
    requeue_file: fs::File,
    /// Cleared by the first failure that leaves the requeue file incomplete.
    requeued: bool,
    delivered: usize,
    dropped: usize,
    oversized: usize,
}

impl<'a> Batch<'a> {
    /// Undelivered lines are streamed to a temp file beside the claim and
    /// published at `path` once the whole batch is confirmed good. Streaming
    /// (instead of buffering in memory) keeps memory bounded even when a
    /// whole `MAILDROP_MAX` (64 MiB) queue is undeliverable; publishing only
    /// the completed temp file keeps a partial file from ever appearing
    /// at `path` for a later reclaim to fold back in and duplicate. A fully delivered batch
    /// leaves the temp file empty, so no empty `MESSAGES.jsonl` is created.
    ///
    /// The worker can write this directory: `create_new` refuses a link
    /// planted at the name, and the random part keeps both a planted file
    /// and the leftover of a killed drain from ever being in the way.
    fn new(path: &'a Path, sender: &'a str, claim: Claim) -> Option<Batch<'a>> {
        let requeue_tmp = path.with_file_name(format!(
            ".{MAILDROP_FILE}.requeue-{}-{}",
            std::process::id(),
            random_id()
        ));
        let Ok(requeue_file) = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&requeue_tmp)
        else {
            // Without a temp file the batch cannot be requeued safely: put
            // the untouched claim back and leave it for the next pass.
            let _ = keep_undelivered(&claim.path, path);
            warn_once(
                path,
                "requeue-tmp",
                &format!(
                    "could not create a requeue file for `{}`; it stays queued",
                    display_safe(sender, false)
                ),
            );
            return None;
        };
        Some(Batch {
            path,
            sender,
            claim,
            offset: 0,
            read_tail: true,
            requeue_tmp,
            requeue_file,
            requeued: true,
            delivered: 0,
            dropped: 0,
            oversized: 0,
        })
    }

    /// Deliver the claim's lines, one window of [`MAILDROP_READ_CAP`] bytes at a
    /// time, and stream the ones that stay queued to the requeue file.
    fn deliver_lines(&mut self, recipients: &mut Recipients<'_>) {
        let cap = MAILDROP_READ_CAP as u64;
        let mut buffer = Vec::new();
        loop {
            if !self.read_window(cap, &mut buffer) {
                self.requeued = false;
                break;
            }
            if buffer.is_empty() {
                self.read_tail = false;
                break;
            }
            let complete = match buffer.iter().rposition(|b| *b == b'\n') {
                Some(last) => last + 1,
                None => 0,
            };
            if complete == 0 {
                if (buffer.len() as u64) < cap {
                    // EOF on an unterminated line: the sender is mid-write.
                    requeue_unterminated(&mut self.requeue_file, &mut self.requeued, &buffer);
                    self.offset += buffer.len() as u64;
                    self.read_tail = false;
                    break;
                }
                // One line longer than the cap. Skip to its newline instead
                // of requeueing it forever: such a line cannot be a message
                // this tool wrote.
                let after = self.offset + buffer.len() as u64;
                self.oversized += 1;
                if let Some(bytes) = skip_to_newline(&mut self.claim.file) {
                    self.offset = after + bytes;
                    continue;
                }
                // EOF inside a line longer than the cap: it can never
                // be parsed. Skipping it to the end is the only way the
                // queue ever shrinks -- leaving `offset` and
                // `read_tail` alone copied the same 4 MiB back into the
                // requeue file on every pass, for ever, with no count
                // and no warning.
                self.offset = self.claim.size;
                self.read_tail = false;
                break;
            }
            for raw in buffer[..complete].split_inclusive(|b| *b == b'\n') {
                if !self.requeued {
                    break;
                }
                match recipients.deliver(self.sender, &raw[..raw.len() - 1]) {
                    Fate::Delivered => self.delivered += 1,
                    Fate::Dropped => self.dropped += 1,
                    Fate::Requeued => {
                        requeue_bytes(&mut self.requeue_file, &mut self.requeued, raw);
                    }
                }
            }
            if !self.requeued {
                break;
            }
            self.offset += complete as u64;
            if complete < buffer.len() {
                self.requeue_fragment(&buffer[complete..]);
                break;
            }
        }
    }

    /// Read the window at `offset`; `false` when that fails.
    ///
    /// MSG-01: a seek/read failure mid-batch used to break the loop
    /// with `requeued` still true, so the empty requeue published
    /// and the whole claim was deleted — undelivered lines lost
    /// silently. The caller marks the batch unrequeued instead: the recovery
    /// in `publish_undelivered` either puts the claim back whole (nothing
    /// delivered yet) or publishes only the undelivered subset already
    /// streamed, and the loss (if any) is warned about once here.
    fn read_window(&mut self, cap: u64, buffer: &mut Vec<u8>) -> bool {
        let file = &mut self.claim.file;
        if file.seek(std::io::SeekFrom::Start(self.offset)).is_err() {
            warn_once_loss(
                self.path,
                "seek",
                &format!(
                    "could not seek the claimed queue for `{}`; recovery keeps only confirmed-undelivered lines",
                    display_safe(self.sender, false)
                ),
            );
            return false;
        }
        buffer.clear();
        if file.take(cap).read_to_end(buffer).is_err() {
            warn_once_loss(
                self.path,
                "read",
                &format!(
                    "could not read the claimed queue for `{}`; recovery keeps only confirmed-undelivered lines",
                    display_safe(self.sender, false)
                ),
            );
            return false;
        }
        true
    }

    /// Keep the partial line at the end of a window, and let
    /// the unread tail follow it. When that tail exists, the
    /// fragment's continuation is copied right after it by
    /// `keep_unread_tail`, so the fragment is streamed verbatim; terminating it
    /// there would split one line into two invalid ones and lose the message.
    /// Only a fragment that ends the whole batch (EOF, sender
    /// mid-write) is unterminated for good, and is terminated so the
    /// sender's next line cannot be glued onto it.
    fn requeue_fragment(&mut self, fragment: &[u8]) {
        self.offset += fragment.len() as u64;
        let at_eof = self.offset >= self.claim.size;
        if at_eof {
            requeue_unterminated(&mut self.requeue_file, &mut self.requeued, fragment);
        } else {
            requeue_bytes(&mut self.requeue_file, &mut self.requeued, fragment);
        }
    }

    fn warn_dropped(&self) {
        if self.dropped > 0 || self.oversized > 0 {
            // Name the queue as well as the worker: without it this was the one
            // loss path in the module with no path in the log line, so nothing
            // said which `MESSAGES.jsonl` the lines disappeared from.
            warn_once_loss(
                self.path,
                "dropped-lines",
                &format!(
                    "dropped {} undeliverable and {} oversized line(s) from `{}`",
                    self.dropped,
                    self.oversized,
                    display_safe(&self.path.display().to_string(), false)
                ),
            );
        }
    }

    /// Append whatever the parse loop never reached (the unread tail) to the
    /// requeue file. `read_tail` is false when the loop already consumed that
    /// tail into a partial line it streamed, so there is nothing left to
    /// copy. `io::copy` streams in fixed chunks, so the tail never lands in
    /// memory whole either.
    fn keep_unread_tail(&mut self) {
        let unread = self.claim.size > self.offset;
        let file = &mut self.claim.file;
        if self.requeued
            && unread
            && self.read_tail
            && (file.seek(std::io::SeekFrom::Start(self.offset)).is_err()
                || std::io::copy(file, &mut self.requeue_file).is_err())
        {
            self.requeued = false;
        }
    }

    /// Publish the requeue only once the whole batch is confirmed good. An
    /// empty temp file means every line was delivered: drop it and the claim
    /// without creating an empty `MESSAGES.jsonl`, leaving any queue a
    /// sender created after the claim untouched. Otherwise `publish_claim`
    /// puts the undelivered lines before that live queue (or reserves
    /// `path` atomically when there is none) - never a rename over it -
    /// and a failure cannot leave a partial subset at `path` for a later
    /// reclaim to duplicate.
    fn publish_undelivered(self) {
        let claimed = &self.claim.path;
        let mut requeued = self.requeued;
        if !requeued && self.delivered > 0 {
            // The recovery below publishes the lines streamed so far and drops
            // the claim, so everything after them is gone: putting the claim
            // back would deliver its first lines twice.
            warn_once_loss(
                self.path,
                "requeue-incomplete",
                &format!(
                    "could not save every undelivered line of `{}` (is the disk full?); the last ones are lost",
                    display_safe(&self.path.display().to_string(), false)
                ),
            );
        }
        if requeued {
            let empty = self.requeue_file.metadata().map_or(true, |m| m.len() == 0);
            drop(self.requeue_file);
            if empty {
                let _ = fs::remove_file(&self.requeue_tmp);
                let _ = fs::remove_file(claimed);
            } else if publish_claim(&self.requeue_tmp, self.path) {
                let _ = fs::remove_file(claimed);
            } else {
                requeued = false;
            }
        }
        if !requeued {
            // The requeue could not be published. Recover the on-disk state so
            // a later reclaim cannot re-deliver lines already sent this pass.
            recover_after_failed_publish(
                claimed,
                &self.requeue_tmp,
                self.path,
                self.sender,
                self.delivered,
            );
        }
    }
}

/// Stream `bytes` to the requeue temp file. Streaming (instead of buffering in
/// memory) keeps memory bounded on a large undeliverable batch; the temp file
/// is published at the queue path only once the whole batch is confirmed good, so
/// a partial write never reaches `path` to be duplicated by a later reclaim.
/// Clears `ok` on a write error so the caller stops and falls back.
fn requeue_bytes(file: &mut fs::File, ok: &mut bool, bytes: &[u8]) {
    if *ok && file.write_all(bytes).is_err() {
        *ok = false;
    }
}

/// Stream a line fragment that has no terminating newline to the requeue temp
/// file, and terminate it there.
///
/// A fragment is a line whose writer stopped mid-`write_all` (or was killed).
/// Published back at the queue path byte for byte, its unterminated tail gets
/// glued onto the next line the sender appends - `fragment{"to":...}` - which
/// is a single invalid line the next drain drops, losing a whole message with
/// no trace naming it. Terminating the fragment instead lets the parser judge
/// the fragment on its own: one that cannot be completed is dropped on the next
/// pass, counted in `dropped` and warned about like any other invalid line, and
/// it can no longer corrupt the record that follows it. That is the right
/// compromise: the loss of a fragment that is already unusable rather than the
/// loss of the message queued behind it.
fn requeue_unterminated(file: &mut fs::File, ok: &mut bool, bytes: &[u8]) {
    requeue_bytes(file, ok, bytes);
    requeue_bytes(file, ok, b"\n");
}

/// Identity of a sandbox directory: `(dev, ino, ctime, ctime_nsec)`.
///
/// `ctime` moves with every change `mtime` sees, plus a `chmod` that makes a
/// refused reclaim possible again, and a worker cannot set it back.
type DirStamp = (u64, u64, i64, i64);

/// The stamp of `dir`, or `None` when it is not a real directory: nothing to
/// walk there, and a planted entry is left exactly as found.
fn dir_stamp(dir: &Path) -> Option<DirStamp> {
    use std::os::unix::fs::MetadataExt as _;
    let meta = fs::symlink_metadata(dir).ok()?;
    meta.is_dir()
        .then(|| (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec()))
}

// Sandbox directories already walked for stale claims, with the identity each
// had when it was walked.
//
// A drain pass runs over every worker every 2 s on the dashboard path, where a
// `read_dir` per worker per pass is what this memo exists to avoid. A
// directory's ctime moves when an entry is created, renamed or removed in it,
// and a claim only ever appears through a rename, so a claim cannot be
// invisible to a pass that compares the identity.
thread_local! {
    static RECLAIMED_DIRS: RefCell<HashMap<PathBuf, DirStamp>> = RefCell::new(HashMap::new());
}

/// Reclaim stale `.draining-` claims in `dir`, walking the directory only when
/// it changed since the last walk here.
///
/// One `stat` per worker per pass is the whole budget: the walk and the
/// registry lock are paid for only when the directory's identity moved.
///
/// The identity is taken under the lock and before the walk, so a change made
/// by another drain or by the walk itself costs one more walk and is never
/// missed. It is remembered only once it is a few seconds old: a filesystem
/// with coarse timestamps gives two changes in the same tick the same stamp.
fn reclaim_when_dir_changed(root: &Path, dir: &Path, workers: usize) {
    const SEEN_MIN: usize = 1024;
    const COARSEST_TICK_SECS: i64 = 2;
    // No sandbox directory, so no claim can live there. Nothing is remembered,
    // so a later `mkdir` is a change the next pass sees.
    let Some(stamp) = dir_stamp(dir) else {
        return;
    };
    if RECLAIMED_DIRS.with(|seen| seen.borrow().get(dir) == Some(&stamp)) {
        return;
    }
    // The same lock discipline as the drain itself: under the registry lock no
    // other drainer can be claiming or publishing, so this walk cannot race
    // one. A read-only caller cannot take the lock and has no queue to drain,
    // so it skips, exactly as the drain does.
    let Ok(_lock) = registry::lock(root) else {
        return;
    };
    if refuse_symlinked_sandbox_dir(&dir.join(MAILDROP_FILE)).is_err() {
        return;
    }
    let Some(stamp) = dir_stamp(dir) else {
        return;
    };
    let settled = reclaim_stale_draining(dir);
    let now = i64::try_from(crate::util::now_secs()).unwrap_or(i64::MAX);
    if !settled || now.saturating_sub(stamp.2) <= COARSEST_TICK_SECS {
        return;
    }
    RECLAIMED_DIRS.with(|seen| {
        let mut seen = seen.borrow_mut();
        // Bound the memo like `LOSS_WARNED`: a long-lived dashboard must not
        // grow it forever. The bound follows the registry, or a pass over more
        // directories than it holds would clear it every time and walk them all.
        if seen.len() >= SEEN_MIN.max(workers.saturating_mul(2)) {
            seen.clear();
        }
        seen.insert(dir.to_path_buf(), stamp);
    });
}

/// Publish a claimed batch back at the queue path, before any queue a
/// sender created after the claim (see `publish_claim` in
/// `crate::messages::reclaim`): a plain rename back would overwrite
/// that live queue and lose its lines. `false` when the publication
/// fails, in which case the caller must leave the claimed file alone.
fn keep_undelivered(claimed: &Path, path: &Path) -> bool {
    publish_claim(claimed, path)
}

/// Recover the on-disk state after a batch's requeue could not be published.
///
/// `claimed` holds every original line; `requeue_tmp` holds only the lines not
/// delivered this pass (and may be incomplete after a write error). Restoring
/// the full claim when lines were already delivered would re-deliver them on a
/// later reclaim, so the undelivered subset is published instead: a lost tail is
/// preferred to a duplicate. Only when nothing was delivered is the whole claim
/// put back, since it then holds exactly the undelivered lines.
fn recover_after_failed_publish(
    claimed: &Path,
    requeue_tmp: &Path,
    path: &Path,
    name: &str,
    delivered: usize,
) {
    if delivered == 0 {
        let _ = fs::remove_file(requeue_tmp);
        if !keep_undelivered(claimed, path) {
            warn_once_loss(
                claimed,
                "requeue-keep-failed",
                &format!(
                    "could not requeue `{}`; it was kept as {}",
                    display_safe(name, false),
                    display_safe(&claimed.display().to_string(), false)
                ),
            );
        }
        return;
    }
    // Lines were already delivered: publish only the undelivered subset. If even
    // that fails, drop both files rather than leave the full claim for a later
    // reclaim to re-deliver — loss is preferred to duplication.
    if publish_claim(requeue_tmp, path) {
        let _ = fs::remove_file(claimed);
    } else {
        let _ = fs::remove_file(requeue_tmp);
        let _ = fs::remove_file(claimed);
        warn_once_loss(
            claimed,
            "requeue-dropped",
            &format!(
                "could not requeue `{}`; undelivered lines were dropped to avoid re-delivering lines already sent",
                display_safe(name, false)
            ),
        );
    }
}

#[cfg(test)]
mod tests;
