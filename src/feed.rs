//! Line counts for the two durable channels a worker writes: the outbox
//! (`OUTBOX.jsonl`) and the message log (`<stem>.messages.jsonl`).
//!
//! The dashboard shows an unread badge per row, so it needs to know how much
//! each channel holds. Counting lines by reading both files on every refresh
//! would put a read of every worker's history on the 2 s path; this module
//! keeps the count from the previous pass and reads only the bytes appended
//! since then. A pass with nothing new therefore costs one `stat` per file per
//! worker — two syscalls per worker per 2 s, which is the budget at 1000
//! workers — and reads nothing.

use std::collections::HashMap;
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::Arc;

use crate::inbox;
use crate::messages;
use crate::registry::Worker;

/// Cap on the bytes one pass will read to extend a count. A worker that wrote
/// more than this between two refreshes is read up to this cap now and the rest
/// on the next pass, so a sustained writer never forces a full recount (nor
/// stalls the refresh thread) — the badge catches up over ticks.
const MAX_DELTA: u64 = 1 << 20;
/// A recount walks the whole file; beyond this it is not a feed.
const MAX_RECOUNT: u64 = 64 << 20;

/// One worker's channels, as the refresh pass reports them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Feed {
    /// The worker's name, shared with the memo's key: a pass clones this
    /// `Arc` (a refcount bump) rather than allocating a fresh `String` per
    /// worker per pass.
    pub name: Arc<str>,
    /// Lines in the outbox plus lines in the message log.
    pub lines: u64,
    /// Whether the channels gained at least one line this pass. An idle pass
    /// reports `false` for every worker, so a caller can skip the one read that
    /// is not a count (the result head) without re-deriving growth from the
    /// cumulative `lines`.
    pub grew: bool,
}

#[derive(Clone, Copy, Default)]
struct Counted {
    bytes: u64,
    lines: u64,
    /// Identity of the file these counts came from (`(dev, ino)`), or `None`
    /// when there was no file. A reused worker name in a different `dir` points
    /// at a different outbox; a differing identity forces a recount instead of
    /// resuming the old file's byte offset in the new one.
    id: Option<(u64, u64)>,
}

#[derive(Clone, Default)]
struct Channels {
    outbox: Counted,
    messages: Counted,
    /// The pass that last saw this worker, so a pass can drop the entries of
    /// records that have gone without rebuilding the map.
    seen: u64,
    /// The worker's name, kept so the reported `Feed` label is a refcount
    /// clone of this allocation rather than a fresh `String` per pass.
    name: Arc<str>,
}

/// What one pass asked of the filesystem. Every field is a plain counter, so
/// recording it costs no allocation on the per-worker path.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Cost {
    /// `lstat` calls (`fs::symlink_metadata`), one per channel per worker by
    /// design: the path itself must be checked, not only its target.
    pub stats: usize,
    /// Files actually opened, including the whole-file read of a recount.
    pub opened: usize,
    /// Bytes read out of those files.
    pub bytes_read: u64,
}

/// Remembers the last count per worker so a pass reads only what is new.
#[derive(Default)]
pub struct Counter {
    counted: HashMap<Arc<str>, Channels>,
    /// Bumped once per `scan`, so `counted` can be updated in place and the
    /// entries of vanished workers found without a second map.
    generation: u64,
    /// What the most recent pass cost, so "an idle pass reads nothing" is
    /// measured rather than argued.
    cost: Cost,
    /// Bytes this counter has read since it was created, kept for callers that
    /// want the lifetime figure rather than the last pass.
    read: u64,
}

impl Counter {
    /// What the last `scan` cost. A pass over unchanged files reports
    /// `opened == 0, bytes_read == 0` and exactly one `stat` per channel.
    #[cfg(test)]
    pub fn cost(&self) -> Cost {
        self.cost
    }

    /// Bytes read from channel files so far. Only the tests read it.
    #[cfg(test)]
    pub fn read_bytes(&self) -> u64 {
        self.read
    }

    /// Count both channels of every worker. Entries for workers that are no
    /// longer listed are dropped in the same pass, so the memo stays the size
    /// of the registry rather than its history.
    pub fn scan(&mut self, root: &Path, workers: &[Worker]) -> Vec<Feed> {
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        let mut feed = Vec::with_capacity(workers.len());
        let mut cost = Cost::default();
        for worker in workers {
            // The memo is updated in place: a record that is already counted
            // keeps its key allocation, and the entry is looked up once, so an
            // idle pass allocates nothing per worker beyond the `Feed` it
            // reports. The memo key is an `Arc<str>`; the reported row's label
            // clones that same allocation (a refcount bump) instead of a fresh
            // `String` per worker per pass.
            let name = &*worker.name;
            let (lines, grew, label);
            if let Some(slot) = self.counted.get_mut(name) {
                let before = slot.outbox.lines + slot.messages.lines;
                let (channels, channel_cost) = scan_one(root, worker, slot.clone());
                add(&mut cost, channel_cost);
                label = Arc::clone(&channels.name);
                lines = channels.outbox.lines + channels.messages.lines;
                grew = lines > before;
                *slot = Channels {
                    seen: generation,
                    ..channels
                };
            } else {
                let (channels, channel_cost) = scan_one(root, worker, Channels::default());
                add(&mut cost, channel_cost);
                lines = channels.outbox.lines + channels.messages.lines;
                grew = lines > 0;
                label = Arc::from(name);
                self.counted.insert(
                    Arc::clone(&label),
                    Channels {
                        seen: generation,
                        name: Arc::clone(&label),
                        ..channels
                    },
                );
            }
            feed.push(Feed {
                name: label,
                lines,
                grew,
            });
        }
        // Always evict by generation, not only when the lengths disagree: a
        // registry of constant size with name churn (kill + spawn) keeps
        // `counted.len() == workers.len()` while a dead entry lingers, so a
        // length guard would let the memo grow without bound. The retain is
        // O(registry) and keeps the memo the size of the registry, not its
        // history.
        self.counted
            .retain(|_, channels| channels.seen == generation);
        self.read += cost.bytes_read;
        self.cost = cost;
        feed
    }
}

fn add(total: &mut Cost, one: Cost) {
    total.stats += one.stats;
    total.opened += one.opened;
    total.bytes_read += one.bytes_read;
}

/// Count one worker's two channels, starting from what the previous pass knew.
fn scan_one(root: &Path, worker: &Worker, previous: Channels) -> (Channels, Cost) {
    // Borrow the worker's name for the outbox path instead of allocating a
    // component `String` per worker per pass (see `inbox::outbox_path_into`).
    let (outbox, outbox_cost) =
        count(&inbox::outbox_path_into(&worker.name, &worker.dir), previous.outbox);
    let (messages, messages_cost) =
        count(&messages::log_path(root, &worker.name), previous.messages);
    let mut cost = Cost::default();
    add(&mut cost, outbox_cost);
    add(&mut cost, messages_cost);
    (
        Channels {
            outbox,
            messages,
            seen: previous.seen,
            name: previous.name,
        },
        cost,
    )
}

/// Extend a count to the file's current length.
///
/// Both channels are append-only JSONL written one complete line at a time, so
/// the number of `\n` bytes is the number of records. A file that shrank
/// (rotated, truncated, replaced) is recounted from the start rather than
/// silently keeping its high-water mark.
///
/// Returns the new count and what the call cost, so a caller can prove that an
/// unchanged file is a stat and nothing else.
fn count(path: &Path, previous: Counted) -> (Counted, Cost) {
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
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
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

fn recount(path: &Path, previous: Counted, id: Option<(u64, u64)>, mut cost: Cost) -> (Counted, Cost) {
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
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return (previous, cost),
        }
    }
    // Trust the bytes actually read over the `stat` that preceded them: the
    // file can grow between the two calls.
    cost.bytes_read = bytes;
    (Counted { bytes, lines, id }, cost)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worker::Health;

    fn worker(dir: &Path, name: &str) -> Worker {
        Worker {
            name: name.into(),
            harness: "omp".into(),
            task: "tick".into(),
            dir: dir.into(),
            session: format!("mx-{}", name).into(),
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

    fn outbox_of(tmp: &crate::util::TempRoot, name: &str) -> std::path::PathBuf {
        let path = inbox::outbox_path(&worker(tmp, name));
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        path
    }

    #[test]
    fn counts_lines_and_reads_only_the_growth() {
        let tmp = crate::util::TempRoot::new("grow");
        let w = worker(&tmp, "alpha");
        let outbox = outbox_of(&tmp, "alpha");
        fs::write(&outbox, "one\ntwo\n").unwrap();
        let mut counter = Counter::default();
        let first = counter.scan(&tmp, std::slice::from_ref(&w));
        assert_eq!(first[0].lines, 2);

        let mut file = fs::OpenOptions::new().append(true).open(&outbox).unwrap();
        use std::io::Write;
        file.write_all(b"three\n").unwrap();
        let second = counter.scan(&tmp, &[w]);
        assert_eq!(second[0].lines, 3, "only the appended line is counted");
    }

    #[test]
    fn an_unchanged_file_keeps_its_count() {
        let tmp = crate::util::TempRoot::new("idle");
        let w = worker(&tmp, "alpha");
        let outbox = outbox_of(&tmp, "alpha");
        fs::write(&outbox, "one\n").unwrap();
        let mut counter = Counter::default();
        let first = counter.scan(&tmp, std::slice::from_ref(&w));
        let second = counter.scan(&tmp, &[w]);
        assert_eq!(first[0].lines, second[0].lines, "the count must not drift");
        assert!(first[0].grew, "the first pass sees the existing line as new");
        assert!(!second[0].grew, "an unchanged pass reports no growth");
    }

    /// The dashboard gates its one non-count read (the result head) on this:
    /// a pass that appended nothing must report `grew == false` for every
    /// worker, so no outbox is reopened.
    #[test]
    fn grew_is_true_only_on_the_pass_that_appended() {
        let tmp = crate::util::TempRoot::new("grew");
        let w = worker(&tmp, "alpha");
        let outbox = outbox_of(&tmp, "alpha");
        fs::write(&outbox, "one\n").unwrap();
        let mut counter = Counter::default();
        assert!(counter.scan(&tmp, std::slice::from_ref(&w))[0].grew);
        assert!(!counter.scan(&tmp, std::slice::from_ref(&w))[0].grew, "idle pass grows nothing");

        use std::io::Write;
        fs::OpenOptions::new()
            .append(true)
            .open(&outbox)
            .unwrap()
            .write_all(b"two\n")
            .unwrap();
        assert!(counter.scan(&tmp, std::slice::from_ref(&w))[0].grew, "the appended line grows");
        assert!(!counter.scan(&tmp, std::slice::from_ref(&w))[0].grew, "and only that pass");
    }

    #[test]
    fn a_truncated_file_is_recounted_from_the_start() {
        let tmp = crate::util::TempRoot::new("trunc");
        let w = worker(&tmp, "alpha");
        let outbox = outbox_of(&tmp, "alpha");
        fs::write(&outbox, "one\ntwo\nthree\n").unwrap();
        let mut counter = Counter::default();
        assert_eq!(counter.scan(&tmp, std::slice::from_ref(&w))[0].lines, 3);

        fs::write(&outbox, "fresh\n").unwrap();
        let after = counter.scan(&tmp, &[w]);
        assert_eq!(after[0].lines, 1, "a rotated file starts over");
    }

    /// A name reused in a different `dir` points at a different outbox file.
    /// The memo is keyed by name, so without a file-identity check the second
    /// worker would resume from the first file's byte offset and undercount.
    #[test]
    fn a_reused_name_in_another_dir_is_recounted() {
        let tmp = crate::util::TempRoot::new("reused");
        let dir_a = tmp.join("a");
        let dir_b = tmp.join("b");
        let wa = worker(&dir_a, "alpha");
        let wb = worker(&dir_b, "alpha");
        let out_a = inbox::outbox_path(&wa);
        let out_b = inbox::outbox_path(&wb);
        fs::create_dir_all(out_a.parent().unwrap()).unwrap();
        fs::create_dir_all(out_b.parent().unwrap()).unwrap();
        fs::write(&out_a, "one\n").unwrap();
        fs::write(&out_b, "a\nb\nc\nd\ne\n").unwrap();
        let mut counter = Counter::default();
        assert_eq!(counter.scan(&tmp, std::slice::from_ref(&wa))[0].lines, 1);
        let feed = counter.scan(&tmp, &[wb]);
        assert_eq!(
            feed[0].lines, 5,
            "a reused name in a new dir must not resume the old file's offset"
        );
    }

    #[test]
    fn the_message_log_adds_to_the_outbox() {
        let tmp = crate::util::TempRoot::new("both");
        let w = worker(&tmp, "alpha");
        let outbox = outbox_of(&tmp, "alpha");
        fs::write(&outbox, "result\n").unwrap();
        messages::append(&tmp, "alpha", "boss", "hi").unwrap();
        messages::append(&tmp, "alpha", "boss", "again").unwrap();
        let feed = Counter::default().scan(&tmp, &[w]);
        assert_eq!(feed[0].lines, 3, "one outbox line plus two messages");
    }

    /// The dashboard's budget at 1000 workers, as a measurement: a pass with
    /// nothing new costs one `stat` per channel and opens nothing. Asserted on
    /// the counters the pass itself filled in, not on a wall clock, because a
    /// timing assertion on a shared machine says more about the scheduler than
    /// about this code.
    #[test]
    fn an_idle_pass_over_a_thousand_workers_opens_nothing() {
        let tmp = crate::util::TempRoot::new("thousand");
        let workers: Vec<Worker> = (0..1000)
            .map(|i| worker(&tmp, &format!("worker-{}", i)))
            .collect();
        let mut counter = Counter::default();
        let first = counter.scan(&tmp, &workers);
        assert_eq!(first.len(), 1000);
        assert_eq!(
            counter.cost(),
            Cost {
                stats: 2000,
                opened: 0,
                bytes_read: 0
            },
            "absent channel files are two stats each and no open"
        );
        assert_eq!(counter.read_bytes(), 0, "no channel files, nothing to read");

        let started = std::time::Instant::now();
        let second = counter.scan(&tmp, &workers);
        let elapsed = started.elapsed();
        assert_eq!(second.len(), 1000);
        assert_eq!(
            counter.cost(),
            Cost {
                stats: 2000,
                opened: 0,
                bytes_read: 0
            },
            "an unchanged pass must stat and open nothing else"
        );
        assert_eq!(
            counter.read_bytes(),
            0,
            "an unchanged pass must not open a channel file"
        );
        assert_eq!(first, second, "counts must not drift between passes");
        assert!(
            elapsed < std::time::Duration::from_millis(500),
            "a pass over 2000 stats took {:?}",
            elapsed
        );
    }

    /// The growth path opens exactly the file that grew and reads exactly the
    /// appended bytes, so the counters measure the delta and not a coincidence
    /// of the idle case.
    #[test]
    fn a_pass_opens_one_file_and_reads_only_the_bytes_that_appeared() {
        let tmp = crate::util::TempRoot::new("delta");
        let w = worker(&tmp, "alpha");
        let outbox = outbox_of(&tmp, "alpha");
        fs::write(&outbox, "one\n").unwrap();
        let mut counter = Counter::default();
        counter.scan(&tmp, std::slice::from_ref(&w));
        assert_eq!(
            counter.cost(),
            Cost {
                stats: 2,
                opened: 1,
                bytes_read: 4
            },
            "the first pass reads the outbox and misses the absent log"
        );
        assert_eq!(counter.read_bytes(), 4);

        let mut file = fs::OpenOptions::new().append(true).open(&outbox).unwrap();
        use std::io::Write;
        file.write_all(b"two\n").unwrap();
        counter.scan(&tmp, &[w]);
        assert_eq!(
            counter.cost(),
            Cost {
                stats: 2,
                opened: 1,
                bytes_read: 4
            },
            "the second pass opens only the file that grew, for only the delta"
        );
        assert_eq!(
            counter.read_bytes(),
            8,
            "the lifetime figure is the first four bytes plus the delta"
        );
    }

    #[test]
    fn a_worker_without_channels_counts_zero() {
        let tmp = crate::util::TempRoot::new("empty");
        let w = worker(&tmp, "alpha");
        let feed = Counter::default().scan(&tmp, &[w]);
        assert_eq!(feed[0].lines, 0);
    }

    /// A worker appending more than `MAX_DELTA` between two passes must not
    /// trigger a full recount: the pass reads at most the cap and the rest is
    /// picked up next tick, so a sustained writer stays bounded and the badge
    /// still catches up.
    #[test]
    fn a_delta_over_the_cap_is_bounded_and_catches_up() {
        let tmp = crate::util::TempRoot::new("flood");
        let w = worker(&tmp, "alpha");
        let outbox = outbox_of(&tmp, "alpha");
        fs::write(&outbox, "one\n").unwrap();
        let mut counter = Counter::default();
        counter.scan(&tmp, std::slice::from_ref(&w));

        // Append more than MAX_DELTA in one go: two lines of ~0.6 MiB each.
        use std::io::Write;
        let mut file = fs::OpenOptions::new().append(true).open(&outbox).unwrap();
        let big = "x".repeat((MAX_DELTA as usize * 3) / 5);
        file.write_all(big.as_bytes()).unwrap();
        file.write_all(b"\n").unwrap();
        file.write_all(big.as_bytes()).unwrap();
        file.write_all(b"\n").unwrap();

        let after = counter.scan(&tmp, std::slice::from_ref(&w));
        assert_eq!(
            counter.cost().bytes_read,
            MAX_DELTA,
            "a pass reads at most the cap, never a full recount"
        );
        assert_eq!(after[0].lines, 2, "only the first appended line is counted");

        let caught = counter.scan(&tmp, std::slice::from_ref(&w));
        assert_eq!(caught[0].lines, 3, "the rest is picked up on the next pass");
    }

    /// A registry of constant size with name churn (kill one, spawn one) keeps
    /// `counted.len() == workers.len()` every pass, so the old length guard
    /// never fired and dead entries accumulated without bound. The memo must
    /// stay the size of the registry, not its history.
    #[test]
    fn name_churn_at_constant_size_does_not_grow_the_memo() {
        let tmp = crate::util::TempRoot::new("churn");
        let mut counter = Counter::default();
        for i in 0..8 {
            let w = worker(&tmp, &format!("worker-{}", i));
            counter.scan(&tmp, std::slice::from_ref(&w));
        }
        assert_eq!(counter.counted.len(), 1, "only the last name is ever live");

        // Steady state: two live names, one dies and one is born each pass.
        let a = worker(&tmp, "a");
        let b = worker(&tmp, "b");
        counter.scan(&tmp, &[a.clone(), b.clone()]);
        for i in 0..50 {
            let fresh = worker(&tmp, &format!("fresh-{}", i));
            let live = if i % 2 == 0 { &a } else { &b };
            counter.scan(&tmp, std::slice::from_ref(live));
            counter.scan(&tmp, &[live.clone(), fresh]);
        }
        assert_eq!(counter.counted.len(), 2, "the memo tracks the registry, not history");
    }

    #[test]
    fn a_symlinked_channel_is_not_followed() {
        let tmp = crate::util::TempRoot::new("symlink");
        let w = worker(&tmp, "alpha");
        let path = inbox::outbox_path(&w);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let target = tmp.join("elsewhere");
        std::fs::write(&target, "a\nb\nc\n").unwrap();
        std::os::unix::fs::symlink(&target, &path).unwrap();
        let mut counter = Counter::default();
        let feed = counter.scan(&tmp, &[w]);
        assert_eq!(feed[0].lines, 0, "a symlink must not be counted");
        assert_eq!(counter.cost().bytes_read, 0, "and must not be read");
    }
}
