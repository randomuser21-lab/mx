//! Extending a single channel's line count to the file's current length.
//!
//! Both channels are append-only JSONL written one complete line at a time, so
//! the number of `\n` bytes is the number of records. A file that shrank
//! (rotated, truncated, replaced) is recounted from the start rather than
//! silently keeping its high-water mark.
//!
//! Every path out of [`count`] is bounded: a pass reads at most
//! [`MAX_RECOUNT`] bytes in a recount and at most [`MAX_DELTA`] on top of that
//! for growth, no matter what the channel looks like. The channel is written by
//! the worker, not by mx, so its size is not a promise.

use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use crate::util::open_regular;

use super::counter::Counted;
use super::Cost;

/// Cap on the bytes one pass will read to extend a count. A worker that wrote
/// more than this between two refreshes is read up to this cap now and the rest
/// on the next pass, so a sustained writer never forces a full recount (nor
/// stalls the refresh thread) — the badge catches up over ticks.
pub(super) const MAX_DELTA: u64 = 1 << 20;
/// Cap on the bytes one recount will read. A recount is a whole-file walk, and
/// a worker's first sight (`previous.id == None`) and a shrink both route
/// through it, so without this cap a single 10 GiB outbox — a channel mx never
/// wrote, but a worker can leave behind — was read end to end on the
/// dashboard's 2 s pass.
pub(super) const MAX_RECOUNT: u64 = 64 << 20;

/// Extend a count to the file's current length.
///
/// Returns the new count and what the call cost, so a caller can prove that an
/// unchanged file is a stat and nothing else.
///
/// A line `skip` takes is not counted: the outbox may hold lines that are not
/// about the worker it is counted for.
pub(super) fn count(path: &Path, previous: Counted, skip: Option<Skip<'_>>) -> (Counted, Cost) {
    let mut cost = Cost {
        stats: 1,
        ..Cost::default()
    };
    // A worker controls its own outbox. A symlink there (to /dev/zero, or to
    // another file) must not turn the dashboard's 2 s pass into an unbounded
    // read; only the regular file mx's own writer appends to is counted. The
    // opens below use `open_regular`, so a FIFO swapped in after this `stat`
    // cannot block the pass either.
    let Ok(meta) = fs::symlink_metadata(path) else {
        return (Counted::default(), cost);
    };
    if !meta.file_type().is_file() {
        return (Counted::default(), cost);
    }
    let len = meta.len();
    let id = Some((meta.dev(), meta.ino()));
    let mtime = (meta.mtime(), meta.mtime_nsec());
    // A different file (a reused name in another dir, or a replacement) must
    // not resume from the previous file's byte offset: that would skip the
    // first `previous.bytes` of the new file and undercount its lines.
    if id != previous.id {
        return recount(path, previous, len, id, mtime, cost, skip);
    }
    // A file this large is not a feed mx wrote; refuse to walk it on a 2 s
    // pass rather than stall the dashboard on a 10 GiB log. The refused file
    // keeps the count the last bounded pass established — never a zero, which
    // would read as "channel empty" — and nothing is memoised for this stat,
    // so the next pass takes the same one-stat decision. This branch sits
    // above the stat-only one on purpose: an over-cap channel stays refused
    // whether or not its size and mtime happen to match what was sampled.
    if len > MAX_RECOUNT {
        return (previous, cost);
    }
    // A `partial` memo is only a sample of the head of a file that was over
    // the cap; it is not a delta base, because the bytes behind it were never
    // counted. Now that the file is under the cap it is recounted in full.
    if previous.partial {
        return recount(path, previous, len, id, mtime, cost, skip);
    }
    // The stat-only path: the same file, the same length and the same
    // modification time is the same count, so nothing is opened. `mtime` is
    // part of that identity and not a decoration — see the branch below.
    if len == previous.bytes && mtime == previous.mtime {
        return (previous, cost);
    }
    // Same length, newer mtime: a rewrite in place. The channels are
    // append-only by contract, but an operator eliding records, or an
    // `fs::write` over the file, produces exactly a same-length, same-inode
    // file with a new mtime; comparing only `len` left the badge wrong until
    // the channel happened to grow. A recount is the only correct answer, and
    // it is bounded by `MAX_RECOUNT` like every other one.
    if len == previous.bytes {
        return recount(path, previous, len, id, mtime, cost, skip);
    }
    if len < previous.bytes {
        return recount(path, previous, len, id, mtime, cost, skip);
    }
    let Ok((mut file, _)) = open_regular(path) else {
        return (previous, cost);
    };
    cost.opened += 1;
    if file.seek(SeekFrom::Start(previous.bytes)).is_err() {
        return recount(path, previous, len, id, mtime, cost, skip);
    }
    // The delta is only a continuation if the byte before the resume point is
    // still a newline. A rewrite in place that came out *longer* keeps the same
    // inode and passes the `len > previous.bytes` test, so resuming there counted
    // newlines from the middle of a record and kept the old line total: the
    // badge was wrong, and stayed wrong until the channel happened to grow past
    // the phantom offset. A recount is the only correct answer.
    if previous.bytes > 0 && !byte_before_is_newline(&mut file, previous.bytes) {
        return recount(path, previous, len, id, mtime, cost, skip);
    }
    // Stream the delta through a stack buffer: counting newlines needs no
    // heap allocation of `delta` bytes (up to `MAX_DELTA`), and no BufReader
    // copy on top of the read. A delta larger than the cap is read up to the
    // cap and the rest is picked up next pass, so a sustained writer never
    // forces a full recount; `bytes` advances by what was actually read.
    let delta = (len - previous.bytes).min(MAX_DELTA);
    let mut file = file.take(delta);
    let mut buf = [0u8; 64 * 1024];
    let mut read = 0u64;
    let mut added = Lines::new(skip);
    loop {
        match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                read += n as u64;
                added.take(&buf[..n]);
            }
            // A signal is not a failure: fall through to the next read. Any
            // other error does drop this pass's delta -- the next pass rebuilds
            // it from the same `previous.bytes`, so nothing is lost for good.
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return (previous, cost),
        }
    }
    cost.bytes_read = read;
    (
        Counted {
            bytes: previous.bytes + read,
            lines: previous.lines + added.count,
            id,
            mtime,
            partial: false,
        },
        cost,
    )
}

/// Says whether a line is left out of the count.
type Skip<'a> = &'a dyn Fn(&[u8]) -> bool;

/// Longest line kept to ask whether it is skipped. A longer one counts.
const MAX_JUDGED: usize = 1 << 20;

/// Counts lines out of buffers that may end anywhere in one.
struct Lines<'a> {
    count: u64,
    skip: Option<Skip<'a>>,
    /// The start of the current line, when it began in an earlier buffer.
    partial: Vec<u8>,
}

impl<'a> Lines<'a> {
    fn new(skip: Option<Skip<'a>>) -> Self {
        Lines {
            count: 0,
            skip,
            partial: Vec::new(),
        }
    }

    fn take(&mut self, buf: &[u8]) {
        let Some(skip) = self.skip else {
            self.count += buf.iter().filter(|b| **b == b'\n').count() as u64;
            return;
        };
        for piece in buf.split_inclusive(|b| *b == b'\n') {
            let ends = piece.ends_with(b"\n");
            if ends && self.partial.is_empty() {
                self.count += u64::from(!skip(piece));
                continue;
            }
            if self.partial.len() <= MAX_JUDGED {
                self.partial.extend_from_slice(piece);
            }
            if ends {
                let skipped = self.partial.len() <= MAX_JUDGED && skip(&self.partial);
                self.count += u64::from(!skipped);
                self.partial.clear();
            }
        }
    }
}

/// Whether the byte at `offset - 1` is a newline, i.e. whether `offset` is a
/// line boundary a delta may resume from.
fn byte_before_is_newline(file: &mut fs::File, offset: u64) -> bool {
    let mut probe = [0u8; 1];
    offset > 0
        && file.seek(SeekFrom::Start(offset - 1)).is_ok()
        && file.read_exact(&mut probe).is_ok()
        && probe[0] == b'\n'
}

fn recount(
    path: &Path,
    previous: Counted,
    len: u64,
    id: Option<(u64, u64)>,
    mtime: (i64, i64),
    mut cost: Cost,
    skip: Option<Skip<'_>>,
) -> (Counted, Cost) {
    // A failed open or read must not be memoised: caching `len` with zero
    // lines would hide the worker's unread badge until the file grew again.
    let Ok((file, _)) = open_regular(path) else {
        return (previous, cost);
    };
    cost.opened += 1;
    // Bound the walk itself. This is the path a worker takes on its *first*
    // sight (there is no previous identity to resume from) and on a shrink, so
    // it is the one place a channel mx never wrote could hold the 2 s pass for
    // as long as its size suggests. Two cases:
    //
    // - the file is at or under `MAX_RECOUNT`: walk it whole, as before;
    // - the file is over it: sample at most `MAX_DELTA` bytes of the head and
    //   mark the memo `partial`. That keeps the pass as cheap as a growth
    //   pass, and keeps the badge honest rather than zero — it reports the
    //   lines of the head instead of claiming an empty channel. A partial memo
    //   is never a delta base (the bytes behind it were never counted): the
    //   caller recounts as soon as the channel is back under the cap, so the
    //   sample cannot be served as a real count for ever.
    // Stream, never buffer: the file is worker-controlled and may be large.
    // Read the file straight into the stack buffer; a BufReader here would only
    // add a 64 KiB heap allocation and, when the read is smaller than its
    // capacity, a second copy of every byte.
    let partial = len > MAX_RECOUNT;
    let cap = if partial { MAX_DELTA } else { MAX_RECOUNT };
    let mut file = file.take(cap);
    let mut buf = [0u8; 64 * 1024];
    let mut bytes = 0u64;
    let mut lines = Lines::new(skip);
    loop {
        match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                bytes += n as u64;
                lines.take(&buf[..n]);
            }
            // A signal is not a failure: fall through to the next read.
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return (previous, cost),
        }
    }
    // Trust the bytes actually read over the `stat` that preceded them: the
    // file can grow between the two calls.
    cost.bytes_read = bytes;
    (
        Counted {
            bytes,
            lines: lines.count,
            id,
            mtime,
            partial,
        },
        cost,
    )
}
