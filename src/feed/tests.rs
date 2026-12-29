use super::count::{MAX_DELTA, MAX_RECOUNT};
use super::*;
use crate::inbox;
use crate::messages;
use crate::registry::Worker;
use crate::worker::Health;
use std::fs;
use std::io::Write as _;
use std::path::Path;

fn worker(dir: &Path, name: &str) -> Worker {
    Worker {
        incarnation: "".into(),
        name: name.into(),
        harness: "omp".into(),
        task: "tick".into(),
        dir: dir.into(),
        session: format!("mx-{name}").into(),
        created: 1,
        updated: 2,
        status: "running".into(),
        orchestrator: "".into(),
        parent: "".into(),
        depth: 0,
        socket: "".into(),
        model: "".into(),
        launch: crate::registry::Launch::default(),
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
    assert!(
        first[0].grew,
        "the first pass sees the existing line as new"
    );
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
    assert!(
        !counter.scan(&tmp, std::slice::from_ref(&w))[0].grew,
        "idle pass grows nothing"
    );
    fs::OpenOptions::new()
        .append(true)
        .open(&outbox)
        .unwrap()
        .write_all(b"two\n")
        .unwrap();
    assert!(
        counter.scan(&tmp, std::slice::from_ref(&w))[0].grew,
        "the appended line grows"
    );
    assert!(
        !counter.scan(&tmp, std::slice::from_ref(&w))[0].grew,
        "and only that pass"
    );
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
        .map(|i| worker(&tmp, &format!("worker-{i}")))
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

    let second = counter.scan(&tmp, &workers);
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
}

/// A rewrite in place that comes out *longer* keeps the inode, so the `len >
/// previous.bytes` test alone let the count resume in the middle of a record and
/// keep the old line total: the badge was wrong and stayed wrong. The resume
/// point must still be a line boundary.
#[test]
fn a_longer_rewrite_in_place_does_not_resume_mid_line() {
    let tmp = crate::util::TempRoot::new("longer-rewrite");
    let w = worker(&tmp, "alpha");
    let outbox = outbox_of(&tmp, "alpha");
    fs::write(&outbox, "a\nb\nc\n").unwrap();
    let mut counter = Counter::default();
    assert_eq!(counter.scan(&tmp, std::slice::from_ref(&w))[0].lines, 3);

    // Same six-byte head, one extra record: 14 bytes instead of 6, same inode.
    fs::write(&outbox, "a\nb\nc\nd\ne\nf\n").unwrap();
    let after = counter.scan(&tmp, std::slice::from_ref(&w));
    assert_eq!(
        after[0].lines, 6,
        "the rewritten channel must be recounted, not resumed mid-record"
    );
}

/// The dashboard skips its one non-count read (the result head) when a worker
/// reports no growth, so growth has to be per channel: a rotation of the message
/// log in the same pass used to mask an append on the outbox in the summed
/// figure, and the row kept a stale result head.
#[test]
fn growth_on_one_channel_survives_a_shrink_on_the_other() {
    let tmp = crate::util::TempRoot::new("grew-per-channel");
    let w = worker(&tmp, "alpha");
    let outbox = outbox_of(&tmp, "alpha");
    fs::write(&outbox, "one\n").unwrap();
    messages::append(&tmp, "alpha", "boss", "first").unwrap();
    messages::append(&tmp, "alpha", "boss", "second").unwrap();
    messages::append(&tmp, "alpha", "boss", "third").unwrap();
    let mut counter = Counter::default();
    assert!(counter.scan(&tmp, std::slice::from_ref(&w))[0].grew);

    // The message log shrinks back to one line while the outbox gains one.
    let log = messages::log_path(&tmp, "alpha");
    let kept = fs::read_to_string(&log)
        .unwrap()
        .lines()
        .next()
        .unwrap()
        .to_string();
    fs::write(&log, format!("{kept}\n")).unwrap();
    fs::OpenOptions::new()
        .append(true)
        .open(&outbox)
        .unwrap()
        .write_all(b"two\n")
        .unwrap();

    let feed = counter.scan(&tmp, std::slice::from_ref(&w));
    assert!(
        feed[0].grew,
        "an outbox append must report growth even when the message log shrank"
    );
}

/// The scan resolves the workers directory once per pass, not once per worker.
/// `messages::log_path` resolves it per worker, and that resolution canonicalizes
/// the project root (a syscall) and hashes it into fresh strings — 2000 times a
/// pass at 1000 workers, all for the same directory. Pinned with a thread-local
/// call counter so a regression that re-resolves per worker fails here.
#[test]
fn a_scan_resolves_the_workers_directory_once_per_pass() {
    let tmp = crate::util::TempRoot::new("dironce");
    let workers: Vec<Worker> = (0..1000)
        .map(|i| worker(&tmp, &format!("worker-{i}")))
        .collect();
    let mut counter = Counter::default();
    crate::registry::reset_workers_dir_calls();
    counter.scan(&tmp, &workers);
    assert_eq!(
        crate::registry::workers_dir_calls(),
        1,
        "one pass over 1000 workers must resolve the workers dir once, not per worker"
    );
}

/// The message-log file name (slug + 64-bit FNV in hex + suffix) is a property
/// of the worker's name, not of the pass. A 2 s refresh over an unchanged
/// registry must derive it once per worker on first sight and then reuse the
/// memoised component; re-hashing and re-formatting 1000 names every pass is
/// pure CPU on the hot path. Instrumented at `file_stem_into` itself so a
/// regression that moves the derivation to another caller still fails here.
#[test]
fn an_idle_pass_does_not_rederive_the_log_stem() {
    let tmp = crate::util::TempRoot::new("stemmemo");
    let workers: Vec<Worker> = (0..1000)
        .map(|i| worker(&tmp, &format!("worker-{i}")))
        .collect();
    let mut counter = Counter::default();
    crate::registry::reset_file_stem_derivations();
    counter.scan(&tmp, &workers);
    assert_eq!(
        crate::registry::file_stem_derivations(),
        1000,
        "one derivation per worker on first sight"
    );
    crate::registry::reset_file_stem_derivations();
    counter.scan(&tmp, &workers);
    assert_eq!(
        crate::registry::file_stem_derivations(),
        0,
        "an unchanged pass must not derive a single stem"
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

/// A channel past `MAX_RECOUNT` must not be walked on the 2 s pass, and that
/// has to hold on a worker's *first* sight too: `previous.id` is `None` there,
/// so the identity check used to route every new worker straight into a
/// whole-file recount and one 10 GiB outbox froze the dashboard. Such a file
/// is sampled (`MAX_DELTA` of its head at most, never a full walk), the badge
/// reports the lines of that head rather than a zero that reads as "channel
/// empty", later passes refuse it on the stat alone, and a channel that comes
/// back under the cap is recounted from the start instead of keeping the
/// sample for ever.
#[test]
fn a_channel_over_the_recount_cap_is_not_walked_in_full() {
    let tmp = crate::util::TempRoot::new("overcap");
    let w = worker(&tmp, "alpha");
    let outbox = outbox_of(&tmp, "alpha");
    // Two real lines, then a hole out past the cap: the file is `MAX_RECOUNT +
    // 1` long without 64 MiB of pages behind it.
    let mut file = fs::File::create(&outbox).unwrap();
    file.write_all(b"one\ntwo\n").unwrap();
    file.set_len(MAX_RECOUNT + 1).unwrap();
    drop(file);

    let mut counter = Counter::default();
    let first = counter.scan(&tmp, std::slice::from_ref(&w));
    assert_eq!(
        first[0].lines, 2,
        "the badge reports the lines it could read, not a zero that says the channel is empty"
    );
    assert!(
        counter.cost().bytes_read <= MAX_DELTA,
        "a first sight of an over-cap channel read {} bytes, more than the {MAX_DELTA} byte sample",
        counter.cost().bytes_read
    );

    let idle = counter.scan(&tmp, std::slice::from_ref(&w));
    assert_eq!(
        idle[0].lines, 2,
        "refusing an over-cap file must not zero its badge"
    );
    assert_eq!(
        counter.cost(),
        Cost {
            stats: 2,
            opened: 0,
            bytes_read: 0
        },
        "an over-cap channel costs one stat per channel and no read"
    );

    // Back under the cap: recounted from the start, so the head sample
    // memoised above cannot outlive the over-cap file.
    fs::write(&outbox, "a\nb\nc\n").unwrap();
    let back = counter.scan(&tmp, std::slice::from_ref(&w));
    assert_eq!(back[0].lines, 3, "a shrunk channel is recounted in full");
}

/// `docs/architecture.md` promises a `stat`-only pass "when size and mtime are
/// unchanged", but only `len` and `(dev, ino)` were compared. A rewrite in
/// place of the same length — an operator eliding records, or an `fs::write`
/// over the channel — kept the old badge until the file happened to grow. The
/// mtime is bumped explicitly because some filesystems have a coarse clock and
/// the two writes here are microseconds apart.
#[test]
fn a_same_length_rewrite_is_seen_through_mtime() {
    let tmp = crate::util::TempRoot::new("mtime");
    let w = worker(&tmp, "alpha");
    let outbox = outbox_of(&tmp, "alpha");
    fs::write(&outbox, "a\nb\nc\n").unwrap();
    let mut counter = Counter::default();
    assert_eq!(counter.scan(&tmp, std::slice::from_ref(&w))[0].lines, 3);

    // Same six bytes, one line instead of three.
    fs::write(&outbox, "a\nbcde").unwrap();
    let bumped = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
    fs::OpenOptions::new()
        .write(true)
        .open(&outbox)
        .unwrap()
        .set_times(std::fs::FileTimes::new().set_modified(bumped))
        .unwrap();

    let after = counter.scan(&tmp, std::slice::from_ref(&w));
    assert_eq!(
        after[0].lines, 1,
        "a same-length rewrite must follow the new content"
    );
    assert_eq!(
        counter.cost(),
        Cost {
            stats: 2,
            opened: 1,
            bytes_read: 6
        },
        "only the rewritten channel is reopened, and only for its six bytes"
    );

    // ... and once the new stat matches the memo, the pass is a stat again.
    counter.scan(&tmp, std::slice::from_ref(&w));
    assert_eq!(
        counter.cost(),
        Cost {
            stats: 2,
            opened: 0,
            bytes_read: 0
        },
        "the new mtime is memoised, so the next pass reads nothing"
    );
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
        let w = worker(&tmp, &format!("worker-{i}"));
        counter.scan(&tmp, std::slice::from_ref(&w));
    }
    assert_eq!(counter.counted.len(), 1, "only the last name is ever live");

    // Steady state: two live names, one dies and one is born each pass.
    let a = worker(&tmp, "a");
    let b = worker(&tmp, "b");
    counter.scan(&tmp, &[a.clone(), b.clone()]);
    for i in 0..50 {
        let fresh = worker(&tmp, &format!("fresh-{i}"));
        let live = if i % 2 == 0 { &a } else { &b };
        counter.scan(&tmp, std::slice::from_ref(live));
        counter.scan(&tmp, &[live.clone(), fresh]);
    }
    assert_eq!(
        counter.counted.len(),
        2,
        "the memo tracks the registry, not history"
    );
}

/// The scan reuses one scratch `PathBuf` per channel across every worker in a
/// pass. This pins that each worker's path is rebuilt from scratch: two workers
/// in different dirs, with different channel contents, must each get their own
/// count and never inherit the previous worker's path or bytes.
#[test]
fn reused_path_buffers_do_not_bleed_between_workers() {
    let tmp = crate::util::TempRoot::new("buffers");
    let dir_a = tmp.join("a");
    let dir_b = tmp.join("b");
    let wa = worker(&dir_a, "alpha");
    let wb = worker(&dir_b, "beta");
    let out_a = inbox::outbox_path(&wa);
    let out_b = inbox::outbox_path(&wb);
    fs::create_dir_all(out_a.parent().unwrap()).unwrap();
    fs::create_dir_all(out_b.parent().unwrap()).unwrap();
    fs::write(&out_a, "one\ntwo\n").unwrap();
    fs::write(&out_b, "x\n").unwrap();
    // A message log for beta only, so the two workers exercise different
    // channel combinations through the same reused buffers.
    messages::append(&tmp, "beta", "boss", "hi").unwrap();

    let feed = Counter::default().scan(&tmp, &[wa, wb]);
    assert_eq!(feed[0].lines, 2, "alpha: two outbox lines, no message log");
    assert_eq!(feed[1].lines, 2, "beta: one outbox line plus one message");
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
