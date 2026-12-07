//! Extending a single channel's line count to the file's current length.
//!
//! Both channels are append-only JSONL written one complete line at a time, so
//! the number of `\n` bytes is the number of records. A file that shrank
//! (rotated, truncated, replaced) is recounted from the start rather than
//! silently keeping its high-water mark.

use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use super::counter::Counted;
use super::Cost;

/// Cap on the bytes one pass will read to extend a count. A worker that wrote
/// more than this between two refreshes is read up to this cap now and the rest
/// on the next pass, so a sustained writer never forces a full recount (nor
/// stalls the refresh thread) — the badge catches up over ticks.
pub(super) const MAX_DELTA: u64 = 1 << 20;
/// A recount walks the whole file; beyond this it is not a feed.
const MAX_RECOUNT: u64 = 64 << 20;

/// Extend a count to the file's current length.
///
/// Returns the new count and what the call cost, so a caller can prove that an
/// unchanged file is a stat and nothing else.
pub(super) fn count(path: &Path, previous: Counted) -> (Counted, Cost) {
    let mut cost = Cost {
        stats: 1,
        ..Cost::default()
    };
    // A worker controls its own outbox. A symlink there (to /dev/zero, or to
    // another file) must not turn the dashboard's 2 s pass into an unbounded
    // read; only the regular file mx's own writer appends to is counted.
    let Ok(meta) = fs::symlink_metadata(path) else {
        return (Counted::default(), cost);
    };
    if !meta.file_type().is_file() {
        return (Counted::default(), cost);
    }
    let len = meta.len();
    let id = Some((meta.dev(), meta.ino()));
    // A different file (a reused name in another dir, or a replacement) must
    // not resume from the previous file's byte offset: that would skip the
    // first `previous.bytes` of the new file and undercount its lines.
    if id != previous.id {
        return recount(path, previous, id, cost);
    }
    if len == previous.bytes {
        return (previous, cost);
    }
    // A file this large is not a feed mx wrote; refuse to walk it on a 2 s
    // pass rather than stall the dashboard on a 10 GiB log.
    if len > MAX_RECOUNT {
        return (previous, cost);
    }
    if len < previous.bytes {
        return recount(path, previous, id, cost);
    }
    let Ok(mut file) = fs::File::open(path) else {
        return (previous, cost);
    };
    cost.opened += 1;
    if file.seek(SeekFrom::Start(previous.bytes)).is_err() {
        return recount(path, previous, id, cost);
    }
    // Stream the delta through a stack buffer: counting newlines needs no
    // heap allocation of `delta` bytes (up to `MAX_DELTA`), and no BufReader
    // memcpy on top of the read. A delta larger than the cap is read up to the
    // cap and the rest is picked up next pass, so a sustained writer never
    // forces a full recount; `bytes` advances by what was actually read.
    let delta = (len - previous.bytes).min(MAX_DELTA);
    let mut file = file.take(delta);
    let mut buf = [0u8; 64 * 1024];
    let mut read = 0u64;
    let mut added = 0u64;
    loop {
        match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                read += n as u64;
                added += buf[..n].iter().filter(|b| **b == b'\n').count() as u64;
            }
            // A signal is not a failure: retry the read rather than
            // dropping this pass's delta.
            // A signal is not a failure: fall through to the next read.
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {},
            Err(_) => return (previous, cost),
        }
    }
    cost.bytes_read = read;
    (
        Counted {
            bytes: previous.bytes + read,
            lines: previous.lines + added,
            id,
        },
        cost,
    )
}

fn recount(
    path: &Path,
    previous: Counted,
    id: Option<(u64, u64)>,
    mut cost: Cost,
) -> (Counted, Cost) {
    // A failed open or read must not be memoised: caching `len` with zero
    // lines would hide the worker's unread badge until the file grew again.
    let Ok(file) = fs::File::open(path) else {
        return (previous, cost);
    };
    cost.opened += 1;
    // Stream, never buffer: the file is worker-controlled and may be large.
    // Read the file straight into the stack buffer; a BufReader here would only
    // add a 64 KiB heap allocation and, when the read is smaller than its
    // capacity, a second copy of every byte.
    let mut file = file;
    let mut buf = [0u8; 64 * 1024];
    let mut bytes = 0u64;
    let mut lines = 0u64;
    loop {
        match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                bytes += n as u64;
                lines += buf[..n].iter().filter(|b| **b == b'\n').count() as u64;
            }
            // A signal is not a failure: fall through to the next read.
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {},
            Err(_) => return (previous, cost),
        }
    }
    // Trust the bytes actually read over the `stat` that preceded them: the
    // file can grow between the two calls.
    cost.bytes_read = bytes;
    (Counted { bytes, lines, id }, cost)
}
