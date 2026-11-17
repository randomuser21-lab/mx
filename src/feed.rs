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
use std::path::Path;

use crate::inbox;
use crate::messages;
use crate::registry::Worker;

/// Cap on the bytes one pass will read to extend a count. A worker that wrote
/// more than this between two refreshes costs one full recount instead of a
/// longer read, so a runaway file cannot stall the refresh thread.
const MAX_DELTA: u64 = 1 << 20;

/// One worker's channels, as the refresh pass reports them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Feed {
    pub name: String,
    /// Lines in the outbox plus lines in the message log.
    pub lines: u64,
    /// Bytes across both files.
    pub bytes: u64,
}

#[derive(Clone, Copy, Default)]
struct Counted {
    bytes: u64,
    lines: u64,
}

#[derive(Clone, Copy, Default)]
struct Channels {
    outbox: Counted,
    messages: Counted,
    /// The pass that last saw this worker, so a pass can drop the entries of
    /// records that have gone without rebuilding the map.
    seen: u64,
}

/// What one pass asked of the filesystem. Every field is a plain counter, so
/// recording it costs no allocation on the per-worker path.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Cost {
    /// `stat` calls (`fs::metadata`), one per channel per worker by design.
    pub stats: usize,
    /// Files actually opened, including the whole-file read of a recount.
    pub opened: usize,
    /// Bytes read out of those files.
    pub bytes_read: u64,
}

/// Remembers the last count per worker so a pass reads only what is new.
#[derive(Default)]
pub struct Counter {
    counted: HashMap<String, Channels>,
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
    pub fn new() -> Self {
        Counter::default()
    }

    /// What the last `scan` cost. A pass over unchanged files reports
    /// `opened == 0, bytes_read == 0` and exactly one `stat` per channel.
    #[allow(dead_code)]
    pub fn cost(&self) -> Cost {
        self.cost
    }

    /// Bytes read from channel files so far. Only the tests read it.
    #[allow(dead_code)]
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
            // keeps its name allocation, and the entry is looked up once, so an
            // idle pass allocates nothing per worker beyond the `Feed` it
            // reports.
            let name = &*worker.name;
            let channels = match self.counted.get_mut(name) {
                Some(slot) => {
                    let (channels, channel_cost) = scan_one(root, worker, *slot);
                    add(&mut cost, channel_cost);
                    *slot = Channels {
                        seen: generation,
                        ..channels
                    };
                    channels
                }
                None => {
                    let (channels, channel_cost) = scan_one(root, worker, Channels::default());
                    add(&mut cost, channel_cost);
                    self.counted.insert(
                        name.to_string(),
                        Channels {
                            seen: generation,
                            ..channels
                        },
                    );
                    channels
                }
            };
            feed.push(Feed {
                name: worker.name.to_string(),
                lines: channels.outbox.lines + channels.messages.lines,
                bytes: channels.outbox.bytes + channels.messages.bytes,
            });
        }
        if self.counted.len() != workers.len() {
            self.counted.retain(|_, channels| channels.seen == generation);
        }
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
    let (outbox, outbox_cost) = count(&inbox::outbox_path(worker), previous.outbox);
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
    let Ok(len) = fs::metadata(path).map(|m| m.len()) else {
        return (Counted::default(), cost);
    };
    if len == previous.bytes {
        return (previous, cost);
    }
    if len < previous.bytes || (len - previous.bytes) > MAX_DELTA {
        return recount(path, len, cost);
    }
    let Ok(mut file) = fs::File::open(path) else {
        return (previous, cost);
    };
    cost.opened += 1;
    if file.seek(SeekFrom::Start(previous.bytes)).is_err() {
        return recount(path, len, cost);
    }
    let delta = len - previous.bytes;
    let mut added = Vec::with_capacity(delta as usize);
    if file.take(delta).read_to_end(&mut added).is_err() {
        return (previous, cost);
    }
    cost.bytes_read = added.len() as u64;
    (
        Counted {
            bytes: len,
            lines: previous.lines + added.iter().filter(|b| **b == b'\n').count() as u64,
        },
        cost,
    )
}

fn recount(path: &Path, len: u64, mut cost: Cost) -> (Counted, Cost) {
    let Ok(mut file) = fs::File::open(path) else {
        return (
            Counted {
                bytes: len,
                lines: 0,
            },
            cost,
        );
    };
    cost.opened += 1;
    let mut bytes = Vec::new();
    match file.read_to_end(&mut bytes) {
        // Trust the bytes actually read over the `stat` that preceded them:
        // the file can grow between the two calls.
        Ok(read) => {
            cost.bytes_read = read as u64;
            (
                Counted {
                    bytes: read as u64,
                    lines: bytes.iter().filter(|b| **b == b'\n').count() as u64,
                },
                cost,
            )
        }
        Err(_) => (
            Counted {
                bytes: len,
                lines: 0,
            },
            cost,
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(tag: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "mx-feed-{}-{}",
                tag,
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("temp dir");
            TempDir { path }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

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
            sandbox: "".into(),
            mx_tools: None,
            objective: "".into(),
        }
    }

    fn outbox_of(tmp: &TempDir, name: &str) -> PathBuf {
        let path = inbox::outbox_path(&worker(&tmp.path, name));
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        path
    }

    #[test]
    fn counts_lines_and_reads_only_the_growth() {
        let tmp = TempDir::new("grow");
        let w = worker(&tmp.path, "alpha");
        let outbox = outbox_of(&tmp, "alpha");
        fs::write(&outbox, "one\ntwo\n").unwrap();
        let mut counter = Counter::new();
        let first = counter.scan(&tmp.path, &[w.clone()]);
        assert_eq!(first[0].lines, 2);
        assert_eq!(first[0].bytes, 8);

        let mut file = fs::OpenOptions::new().append(true).open(&outbox).unwrap();
        use std::io::Write;
        file.write_all(b"three\n").unwrap();
        let second = counter.scan(&tmp.path, &[w]);
        assert_eq!(second[0].lines, 3, "only the appended line is counted");
        assert_eq!(second[0].bytes, 14);
    }

    #[test]
    fn an_unchanged_file_keeps_its_count() {
        let tmp = TempDir::new("idle");
        let w = worker(&tmp.path, "alpha");
        let outbox = outbox_of(&tmp, "alpha");
        fs::write(&outbox, "one\n").unwrap();
        let mut counter = Counter::new();
        let first = counter.scan(&tmp.path, &[w.clone()]);
        let second = counter.scan(&tmp.path, &[w]);
        assert_eq!(first, second);
    }

    #[test]
    fn a_truncated_file_is_recounted_from_the_start() {
        let tmp = TempDir::new("trunc");
        let w = worker(&tmp.path, "alpha");
        let outbox = outbox_of(&tmp, "alpha");
        fs::write(&outbox, "one\ntwo\nthree\n").unwrap();
        let mut counter = Counter::new();
        assert_eq!(counter.scan(&tmp.path, &[w.clone()])[0].lines, 3);

        fs::write(&outbox, "fresh\n").unwrap();
        let after = counter.scan(&tmp.path, &[w]);
        assert_eq!(after[0].lines, 1, "a rotated file starts over");
        assert_eq!(after[0].bytes, 6);
    }

    #[test]
    fn the_message_log_adds_to_the_outbox() {
        let tmp = TempDir::new("both");
        let w = worker(&tmp.path, "alpha");
        let outbox = outbox_of(&tmp, "alpha");
        fs::write(&outbox, "result\n").unwrap();
        messages::append(&tmp.path, "alpha", "boss", "hi").unwrap();
        messages::append(&tmp.path, "alpha", "boss", "again").unwrap();
        let feed = Counter::new().scan(&tmp.path, &[w]);
        assert_eq!(feed[0].lines, 3, "one outbox line plus two messages");
    }

    /// The dashboard's budget at 1000 workers, as a measurement: a pass with
    /// nothing new costs one `stat` per channel and opens nothing. Asserted on
    /// the counters the pass itself filled in, not on a wall clock, because a
    /// timing assertion on a shared machine says more about the scheduler than
    /// about this code.
    #[test]
    fn an_idle_pass_over_a_thousand_workers_opens_nothing() {
        let tmp = TempDir::new("thousand");
        let workers: Vec<Worker> = (0..1000)
            .map(|i| worker(&tmp.path, &format!("worker-{}", i)))
            .collect();
        let mut counter = Counter::new();
        let first = counter.scan(&tmp.path, &workers);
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
        let second = counter.scan(&tmp.path, &workers);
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
        let tmp = TempDir::new("delta");
        let w = worker(&tmp.path, "alpha");
        let outbox = outbox_of(&tmp, "alpha");
        fs::write(&outbox, "one\n").unwrap();
        let mut counter = Counter::new();
        counter.scan(&tmp.path, &[w.clone()]);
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
        counter.scan(&tmp.path, &[w]);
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
        let tmp = TempDir::new("empty");
        let w = worker(&tmp.path, "alpha");
        let feed = Counter::new().scan(&tmp.path, &[w]);
        assert_eq!(feed[0].lines, 0);
        assert_eq!(feed[0].bytes, 0);
    }
}
