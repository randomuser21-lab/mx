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
}

/// Remembers the last count per worker so a pass reads only what is new.
#[derive(Default)]
pub struct Counter {
    counted: HashMap<String, Channels>,
    /// Bytes this counter has read from channel files since it was created.
    /// A pass that only stats leaves it unchanged, which is the property the
    /// idle dashboard depends on; tests assert it instead of timing.
    read: u64,
}

impl Counter {
    pub fn new() -> Self {
        Counter::default()
    }

    /// Bytes read from channel files so far. `scan` adds to this only when a
    /// file actually changed, so an idle pass leaves it where it was. Only the
    /// tests read it: it exists so the "an idle pass reads nothing" claim is a
    /// measurement rather than an argument.
    #[allow(dead_code)]
    pub fn read_bytes(&self) -> u64 {
        self.read
    }

    /// Count both channels of every worker. Entries for workers that are no
    /// longer listed are dropped in the same pass, so the memo stays the size
    /// of the registry rather than its history.
    pub fn scan(&mut self, root: &Path, workers: &[Worker]) -> Vec<Feed> {
        let mut next: HashMap<String, Channels> = HashMap::with_capacity(workers.len());
        let mut feed = Vec::with_capacity(workers.len());
        for worker in workers {
            let previous = self.counted.get(&worker.name).copied().unwrap_or_default();
            let (outbox, outbox_read) = count(&inbox::outbox_path(worker), previous.outbox);
            let (messages, messages_read) = count(
                &messages::log_path(root, &worker.name),
                previous.messages,
            );
            self.read += outbox_read + messages_read;
            feed.push(Feed {
                name: worker.name.clone(),
                lines: outbox.lines + messages.lines,
                bytes: outbox.bytes + messages.bytes,
            });
            next.insert(
                worker.name.clone(),
                Channels {
                    outbox,
                    messages,
                },
            );
        }
        self.counted = next;
        feed
    }
}

/// Extend a count to the file's current length.
///
/// Both channels are append-only JSONL written one complete line at a time, so
/// the number of `\n` bytes is the number of records. A file that shrank
/// (rotated, truncated, replaced) is recounted from the start rather than
/// silently keeping its high-water mark.
///
/// Returns the new count and how many bytes the call read, so a caller can
/// prove that an unchanged file costs a stat and nothing else.
fn count(path: &Path, previous: Counted) -> (Counted, u64) {
    let Ok(len) = fs::metadata(path).map(|m| m.len()) else {
        return (Counted::default(), 0);
    };
    if len == previous.bytes {
        return (previous, 0);
    }
    if len < previous.bytes || (len - previous.bytes) > MAX_DELTA {
        return recount(path, len);
    }
    let Ok(mut file) = fs::File::open(path) else {
        return (previous, 0);
    };
    if file.seek(SeekFrom::Start(previous.bytes)).is_err() {
        return recount(path, len);
    }
    let delta = len - previous.bytes;
    let mut added = Vec::with_capacity(delta as usize);
    if file.take(delta).read_to_end(&mut added).is_err() {
        return (previous, 0);
    }
    (
        Counted {
            bytes: len,
            lines: previous.lines + added.iter().filter(|b| **b == b'\n').count() as u64,
        },
        delta,
    )
}

fn recount(path: &Path, len: u64) -> (Counted, u64) {
    match fs::read(path) {
        // Trust the bytes actually read over the `stat` that preceded them:
        // the file can grow between the two calls.
        Ok(bytes) => {
            let read = bytes.len() as u64;
            (
                Counted {
                    bytes: read,
                    lines: bytes.iter().filter(|b| **b == b'\n').count() as u64,
                },
                read,
            )
        }
        Err(_) => (
            Counted {
                bytes: len,
                lines: 0,
            },
            0,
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
            name: name.to_string(),
            harness: "omp".to_string(),
            task: "tick".to_string(),
            dir: dir.to_path_buf(),
            session: format!("mx-{}", name),
            created: 1,
            updated: 2,
            status: "running".to_string(),
            orchestrator: String::new(),
            parent: String::new(),
            depth: 0,
            socket: String::new(),
            prime_session_file: None,
            prime_session_id: None,
            sandbox: String::new(),
            mx_tools: None,
            objective: String::new(),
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

    /// The dashboard's budget at 1000 workers: a pass with nothing new costs
    /// one stat per channel and reads zero bytes. Measured through the
    /// counter's own read figure instead of a wall clock, because a timing
    /// assertion on a shared machine says more about the scheduler than about
    /// this code.
    #[test]
    fn an_idle_pass_over_a_thousand_workers_reads_nothing() {
        let tmp = TempDir::new("thousand");
        let workers: Vec<Worker> = (0..1000)
            .map(|i| worker(&tmp.path, &format!("worker-{}", i)))
            .collect();
        let mut counter = Counter::new();
        let first = counter.scan(&tmp.path, &workers);
        assert_eq!(first.len(), 1000);
        assert_eq!(counter.read_bytes(), 0, "no channel files, nothing to read");

        let started = std::time::Instant::now();
        let second = counter.scan(&tmp.path, &workers);
        let elapsed = started.elapsed();
        assert_eq!(second.len(), 1000);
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

    /// The growth path reads exactly the appended bytes, so the read figure is
    /// a per-pass measure and not a coincidence of the idle case.
    #[test]
    fn a_pass_reads_only_the_bytes_that_appeared() {
        let tmp = TempDir::new("delta");
        let w = worker(&tmp.path, "alpha");
        let outbox = outbox_of(&tmp, "alpha");
        fs::write(&outbox, "one\n").unwrap();
        let mut counter = Counter::new();
        counter.scan(&tmp.path, &[w.clone()]);
        assert_eq!(counter.read_bytes(), 4, "the first pass reads the file");

        let mut file = fs::OpenOptions::new().append(true).open(&outbox).unwrap();
        use std::io::Write;
        file.write_all(b"two\n").unwrap();
        counter.scan(&tmp.path, &[w]);
        assert_eq!(
            counter.read_bytes(),
            8,
            "the second pass reads only the four appended bytes"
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
