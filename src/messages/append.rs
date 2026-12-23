//! Appending a delivered message to a worker's log, and forgetting it.

use crate::inbox;
use crate::messages::line;
use crate::messages::maildrop_path;
use crate::messages::paths::{cursor_path, log_path, rotated_log_path};
use crate::registry;
use crate::util::display_safe;
use std::fs;
use std::path::{Path, PathBuf};

/// Drop the cursor (and the log) a forgotten worker leaves behind, so a
/// later worker reusing the name starts from a clean slate instead of
/// inheriting a foreign conversation. Called by `mx worker kill --forget`.
pub(crate) fn forget(root: &Path, name: &str) -> Result<(), String> {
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
    // Every removal runs even after one fails: `kill --forget` drops the record
    // before it gets here, so an early return on, say, an `EISDIR` log would
    // leave the rest of the purge -- including up to 8 MiB of `.1` -- behind
    // with nothing left to retry from. The first real error is reported at the
    // end, so the caller still sees that the purge was incomplete.
    let mut first_error: Option<String> = None;
    fn take(first: &mut Option<String>, result: Result<(), String>) {
        if first.is_none() {
            if let Err(e) = result {
                *first = Some(e);
            }
        }
    }
    take(
        &mut first_error,
        ignore_missing(&cursor_path(root, name), "messages cursor"),
    );
    // Every named reader's cursor (and lock file) goes too: a successor
    // reusing the name must not inherit any reader's old position.
    let prefix = format!("{}.messages.", registry::file_stem(name));
    if let Ok(entries) = fs::read_dir(registry::workers_dir(root)) {
        for entry in entries.flatten() {
            let file_name = entry.file_name();
            let Some(file_name) = file_name.to_str() else {
                continue;
            };
            if file_name.starts_with(&prefix)
                && (file_name.ends_with(".cursor") || file_name.ends_with(".cursor.lock"))
            {
                take(
                    &mut first_error,
                    ignore_missing(&entry.path(), "messages cursor"),
                );
            }
        }
    }
    take(
        &mut first_error,
        ignore_missing(&log_path(root, name), "messages log"),
    );
    // The rotated tail is host state too, up to `MESSAGE_LOG_MAX` of it:
    // forgetting a worker that ever filled its log would otherwise leave the
    // whole `.1` behind, unbounded disk growth per forgotten worker.
    take(
        &mut first_error,
        ignore_missing(&rotated_log_path(root, name), "rotated messages log"),
    );
    match first_error {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

/// True when the worker has a message log, even an empty one.
///
/// `symlink_metadata`, not `is_file` (which follows symlinks), for parity with
/// [`crate::inbox::has_outbox`] and with the reader's own refusal: a planted
/// symlink must not report `true` here while `read_channel_pending` refuses it.
/// Otherwise `mx worker messages --all` counted such a worker as having a log,
/// then aborted the whole listing on the reader's error, where `mx worker inbox
/// --all` simply skips the same shape.
pub(crate) fn has_log(root: &Path, name: &str) -> bool {
    match fs::symlink_metadata(log_path(root, name)) {
        Ok(meta) => meta.file_type().is_file(),
        Err(_) => false,
    }
}

/// Append one delivered message to the worker's log.
///
/// Append-only, same reasoning as the outbox: a cursor points into this
/// file by byte offset and a rewrite would shift it. Called only after a
/// send succeeded, so the log records what landed, not what was aimed.
pub(crate) fn append(root: &Path, name: &str, from: &str, text: &str) -> Result<PathBuf, String> {
    let first = match append_to(root, name, from, text) {
        Ok(path) => return Ok(path),
        Err(first) => first,
    };
    // A worker that cannot write the shared workers directory queues the
    // message beside its own OUTBOX instead; the host drains the queue on
    // refresh, so a queued line is a pending delivery, not a failure. The queue
    // belongs to the *sender*, so a send with no resolvable sender (the bare
    // CLI, with no worker record behind its identity) has nowhere to queue: the
    // first error is returned and `worker::send_as` logs it, which means the
    // message landed but the log has no record of it.
    let worker = if from.trim().is_empty() {
        // The bare CLI names no sender; the caller's own identity decides
        // which queue is writable.
        crate::identity::caller_identity(root)
            .and_then(|who| registry::find(root, &who).ok().flatten())
    } else {
        registry::find(root, from).ok().flatten()
    };
    let Some(worker) = worker else {
        return Err(first);
    };
    inbox::append_line_path(&maildrop_path(&worker), &line(name, from, text))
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
pub(crate) const MESSAGE_LOG_MAX: u64 = 8 << 20;

pub(crate) fn append_to(root: &Path, to: &str, from: &str, text: &str) -> Result<PathBuf, String> {
    let path = log_path(root, to);
    // Bound the append-only log by rotation: a reader whose cursor the rename
    // left behind detects the new generation (its persisted fingerprint no
    // longer matches the fresh file), drains its unread `.1` tail when the
    // `.1` is provably its generation, and resets to the fresh file's start
    // -- the same path `read_channel` takes for a truncated log, plus the
    // `.1` drain. See the delivery contract in `crate::inbox::read`.
    inbox::rotate_past(&path, MESSAGE_LOG_MAX);
    inbox::append_line_path(&path, &line(to, from, text))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::messages::test_support::{
        append_two, fields, read_now, rotated_log_path, sample, temp_root,
    };

    #[test]
    fn a_multiline_message_records_as_one_line() {
        let root = temp_root("multiline");
        let w = sample("kid");
        append(&root, "kid", "lead", "line one\nline two").unwrap();
        let outcome = read_now(&root, &w);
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

    /// A planted symlink at the log path is not a log: `has_log` refuses it the
    /// way `inbox::has_outbox` does, so `mx worker messages --all` skips that
    /// worker instead of aborting the whole listing on the reader's refusal.
    #[test]
    fn has_log_refuses_a_symlinked_log() {
        let root = temp_root("has-log-symlink");
        let target = root.join("elsewhere.jsonl");
        fs::write(&target, "{\"kind\":\"message\"}\n").unwrap();
        std::os::unix::fs::symlink(&target, log_path(&root, "kid")).unwrap();
        assert!(!has_log(&root, "kid"));
        assert!(!has_log(&root, "absent"));
    }

    #[test]
    fn forget_removes_the_rotated_log_too() {
        let root = temp_root("forget-rotated");
        // Same shape the rotation test uses: fill the log to the cap, then
        // append once more so the full file becomes `.1`.
        let filler = "x".repeat(MESSAGE_LOG_MAX as usize - 40);
        append(&root, "kid", "lead", &filler).unwrap();
        append(&root, "kid", "lead", "after rotate").unwrap();
        assert!(
            rotated_log_path(&root, "kid").is_file(),
            "the fixture must have rotated the log to `.1`"
        );
        forget(&root, "kid").unwrap();
        assert!(!log_path(&root, "kid").exists());
        assert!(
            !crate::messages::paths::rotated_log_path(&root, "kid").exists(),
            "forget must drop the rotated log: it is host state, up to MESSAGE_LOG_MAX"
        );
        // A forget with nothing left stays a success: kill --forget must not
        // fail because a worker wrote little or nothing.
        forget(&root, "kid").unwrap();
    }

    #[test]
    fn forget_removes_log_and_cursor_and_tolerates_absence() {
        let root = temp_root("forget");
        append_two(&root, "kid");
        let w = sample("kid");
        // Leave a cursor behind too.
        let _ = read_now(&root, &w).lines;
        let named_cursor = crate::messages::paths::cursor_path_for_reader(
            &root,
            "kid",
            &crate::inbox::ReaderKey::resolved(Some("alice")),
        );
        fs::write(&named_cursor, "{}\n").unwrap();
        forget(&root, "kid").unwrap();
        assert!(!log_path(&root, "kid").exists());
        assert!(!cursor_path(&root, "kid").exists());
        assert!(
            !named_cursor.exists(),
            "forget must remove per-reader message cursors too"
        );
        // Absent files are fine: kill --forget must always clean up.
        forget(&root, "kid").unwrap();
    }
}
