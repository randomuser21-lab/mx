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
//!
//! The module is split by concern:
//! - [`paths`] locates the log, cursor and outbound queue on disk.
//! - [`mod@line`] renders the JSON line one delivered message records as.
//! - [`mod@append`] writes a delivered message (or queues it) and forgets a worker.
//! - [`drain`] moves worker-queued lines into the recipients' logs.
//! - [`reclaim`] folds back claims a crashed drain left behind.
//! - [`route`] parses one queued line and rate-limits warnings.

mod append;
mod drain;
mod line;
mod paths;
mod reclaim;
mod route;

#[cfg(test)]
mod test_support;

pub(crate) use append::{append, forget, has_log};
pub(crate) use drain::drain_maildrops;
pub(crate) use line::line;
pub(crate) use paths::{cursor_path_for_reader, log_path, maildrop_path};
pub(crate) use paths::{log_component, log_path_into_component};

use crate::inbox::{Options, PendingRead, ReaderKey};
use crate::registry::Worker;
use std::path::Path;

/// Scan since one named reader's cursor without saving: deliver the
/// outcome first, then `commit()` the returned pending read (the
/// ack-after-delivery API of `crate::inbox::read_channel_pending`).
pub(crate) fn read_pending_for_reader(
    root: &Path,
    worker: &Worker,
    options: &Options,
    reader: &ReaderKey,
) -> Result<PendingRead, String> {
    // The orphan sweep lives in the inbox reader, so a project that only ever
    // reads `mx worker messages` never ran it: dead message logs and their `.1`
    // stayed for ever. It is one-shot per process, so calling it from either
    // channel costs one listing whichever surface is used first.
    crate::inbox::gc_cursors(root);
    crate::inbox::read_channel_pending(
        root,
        &log_path(root, &worker.name),
        &cursor_path_for_reader(root, &worker.name, reader),
        "messages",
        options,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inbox::Cursor;
    use crate::inbox::Outcome;
    use crate::messages::test_support::{append_two, fields, read_now, sample, temp_root};
    use crate::registry::Worker;
    use std::fs;
    use std::io::Write;
    use std::path::Path;

    /// Scan since `reader`'s cursor via the pending API and commit at
    /// once (a failed save degrades to a `cursor not saved` warning),
    /// as the former commit-before-return wrappers did.
    fn read_with_reader(
        root: &Path,
        worker: &Worker,
        options: &Options,
        reader: &crate::inbox::ReaderKey,
    ) -> Outcome {
        let mut pending = read_pending_for_reader(root, worker, options, reader).unwrap();
        if let Err(e) = pending.commit() {
            pending
                .outcome
                .warnings
                .push(format!("cursor not saved: {e}"));
        }
        pending.outcome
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
        let cursor = outcome.cursor.expect("cursor");
        let next = read_now(&root, &w);
        assert!(next.lines.is_empty(), "cursor did not advance");

        // A replay from that cursor returns the *next* messages, and it
        // does not move the stored position: nothing new arrived, so the
        // replay is empty but still yields a cursor.
        let since = Cursor::decode(&cursor).expect("valid cursor");
        let replay = read_with_reader(
            &root,
            &w,
            &Options {
                since: Some(since),
                ..Default::default()
            },
            &crate::inbox::ReaderKey::legacy(),
        );
        assert!(replay.lines.is_empty());
        assert_eq!(replay.cursor.as_deref(), Some(cursor.as_str()));

        // A message lands. The replay still sees it, and the stored
        // position still does not: the consuming read owns it.
        append(&root, "kid", "lead", "third").unwrap();
        let replay = read_with_reader(
            &root,
            &w,
            &Options {
                since: Some(since),
                ..Default::default()
            },
            &crate::inbox::ReaderKey::legacy(),
        );
        assert_eq!(replay.lines.len(), 1);
        assert_eq!(fields(&replay.lines[0])["text"], "\"third\"");
        // The replay cursor advanced past the new line, but only in its
        // own reply: the stored position stayed at the old cursor.
        assert_ne!(replay.cursor.as_deref(), Some(cursor.as_str()));
        let after = read_now(&root, &w);
        assert_eq!(after.lines.len(), 1, "replay disturbed the stored cursor");
        assert_eq!(fields(&after.lines[0])["text"], "\"third\"");

        // A replay from zero rereads the whole log without consuming it.
        let all = read_with_reader(
            &root,
            &w,
            &Options {
                since: Some(Cursor::default()),
                ..Default::default()
            },
            &crate::inbox::ReaderKey::legacy(),
        );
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
        let outcome = read_with_reader(
            &root,
            &w,
            &Options::default(),
            &crate::inbox::ReaderKey::legacy(),
        );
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
        let replay = read_with_reader(
            &root,
            &w,
            &Options {
                persist: false,
                ..Default::default()
            },
            &crate::inbox::ReaderKey::legacy(),
        );
        assert_eq!(replay.lines.len(), 2);
        assert!(!cursor_path_for_reader(&root, "kid", &crate::inbox::ReaderKey::legacy()).exists());
        // The lines are still unread by any later consuming pass.
        let plain = read_now(&root, &w);
        assert_eq!(plain.lines.len(), 2);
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
    fn two_named_readers_read_the_log_independently() {
        let root = temp_root("per-reader");
        let w = sample("kid");
        append_two(&root, "kid");
        let options = Options {
            since: None,
            reset: false,
            persist: true,
        };
        let alice = read_with_reader(
            &root,
            &w,
            &options,
            &crate::inbox::ReaderKey::resolved(Some("alice")),
        );
        assert_eq!(alice.lines.len(), 2);
        let bob = read_with_reader(
            &root,
            &w,
            &options,
            &crate::inbox::ReaderKey::resolved(Some("bob")),
        );
        assert_eq!(
            bob.lines.len(),
            2,
            "the second named reader must not be starved by the first reader's cursor"
        );
        let again = read_with_reader(
            &root,
            &w,
            &options,
            &crate::inbox::ReaderKey::resolved(Some("alice")),
        );
        assert!(again.lines.is_empty());
    }

    #[test]
    fn a_rotated_log_drains_its_unread_tail_before_the_fresh_lines() {
        let root = temp_root("per-reader-rotate");
        let w = sample("kid");
        append_two(&root, "kid");
        let options = Options {
            since: None,
            reset: false,
            persist: true,
        };
        let reader = crate::inbox::ReaderKey::resolved(Some("alice"));
        let first = read_with_reader(&root, &w, &options, &reader);
        assert_eq!(first.lines.len(), 2);
        append(&root, "kid", "lead", "third").unwrap();
        // Rotate exactly as `rotate_past` does between this reader's polls.
        let log = log_path(&root, "kid");
        let mut rotated = log.as_os_str().to_owned();
        rotated.push(".1");
        fs::rename(&log, std::path::PathBuf::from(rotated)).unwrap();
        append(&root, "kid", "lead", "fourth").unwrap();
        append(&root, "kid", "lead", "fifth").unwrap();
        append(&root, "kid", "lead", "sixth").unwrap();
        let outcome = read_with_reader(&root, &w, &options, &reader);
        let texts: Vec<String> = outcome
            .lines
            .iter()
            .map(|line| fields(line)["text"].clone())
            .collect();
        assert_eq!(
            texts,
            vec![
                "\"third\"".to_string(),
                "\"fourth\"".to_string(),
                "\"fifth\"".to_string(),
                "\"sixth\"".to_string()
            ],
            "{:?}",
            outcome.warnings
        );
        let again = read_with_reader(&root, &w, &options, &reader);
        assert!(again.lines.is_empty(), "{:?}", again.lines);
    }
}
