//! Outbound message log: the durable mirror of the outbox.
//!
//! `worker::send` types text into a worker's pane and, until now, forgot
//! it: an orchestrator steering six children had no record of what it sent,
//! to whom or when. Every successful send now appends one JSON line to
//! `<root>/.multiplexeur/workers/<stem>.messages.jsonl`, and the same
//! cursor discipline as the inbox reads it back: `--json` hands out an
//! encoded cursor and `--since` replays from it without moving the stored
//! position. Like OUTBOX.jsonl the file is append-only, because a stored
//! cursor points into it by byte offset; a rewrite would shift every byte
//! the cursor refers to.
//!
//! A failed send writes nothing: the log records deliveries, not intents.

use crate::inbox::{Cursor, InboxLine, Options, Outcome};
use crate::registry::{self, Json, Worker};
use crate::util::{atomic_write, display_safe, ensure_dir};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

/// `<root>/.multiplexeur/workers/<stem>.messages.jsonl`.
pub fn log_path(root: &Path, name: &str) -> PathBuf {
    registry::workers_dir(root).join(format!("{}.messages.jsonl", registry::file_stem(name)))
}

/// `<root>/.multiplexeur/workers/<stem>.messages.cursor`.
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
pub fn line(from: &str, to: &str, text: &str) -> String {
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
    let path = log_path(root, name);
    // The workers dir exists for any recorded worker, but `send` may target
    // a session-named worker the registry knows only by that derived path,
    // and a fresh project must not fail its first message.
    if let Some(parent) = path.parent() {
        ensure_dir(parent).map_err(|e| {
            format!(
                "cannot create {}: {}",
                display_safe(&parent.display().to_string(), false),
                display_safe(&e.to_string(), false)
            )
        })?;
    }
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| {
            format!(
                "cannot open {}: {}",
                display_safe(&path.display().to_string(), false),
                display_safe(&e.to_string(), false)
            )
        })?;
    writeln!(file, "{}", line(from, name, text)).map_err(|e| {
        format!(
            "cannot append to {}: {}",
            display_safe(&path.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })?;
    Ok(path)
}

/// Read the messages delivered to this worker since the cursor. The same
/// contract as [`crate::inbox::read`] over the message log: complete lines
/// only, a malformed line survives as `"json":null`, an absent file is an
/// empty read rather than an error, and `persist` moves the stored cursor
/// under the project lock.
pub fn read(root: &Path, worker: &Worker, options: &Options) -> Result<Outcome, String> {
    let path = log_path(root, &worker.name);
    if !path.is_file() {
        // Nobody has ever messaged this worker: a normal state, not an error.
        return Ok(Outcome {
            path,
            present: false,
            cursor: None,
            lines: Vec::new(),
            skipped: 0,
            warnings: Vec::new(),
        });
    }
    read_at(root, &worker.name, &path, options)
}

/// The scan itself, shared by this read and the tests. Lives on the log
/// path rather than the outbox path.
fn read_at(
    root: &Path,
    name: &str,
    path: &Path,
    options: &Options,
) -> Result<Outcome, String> {
    // A consuming read is a read-modify-write of the cursor file: it needs
    // the same project lock as the inbox, or two concurrent readers could
    // return the same message twice and a `kill --forget` mid-read could
    // have the cursor it deleted written back afterwards.
    let _lock = if options.persist {
        Some(registry::lock(root)?)
    } else {
        None
    };
    let mut warnings = Vec::new();
    let (mut start, warning) = match options.since {
        Some(since) => (since, None),
        None if options.reset => (Cursor::zero(), None),
        None => load_cursor(root, name),
    };
    warnings.extend(warning);
    let mut file = fs::File::open(path).map_err(|e| {
        format!(
            "cannot open {}: {}",
            display_safe(&path.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })?;
    let size = file
        .metadata()
        .map_err(|e| {
            format!(
                "cannot stat {}: {}",
                display_safe(&path.display().to_string(), false),
                display_safe(&e.to_string(), false)
            )
        })?
        .len();
    if start.byte_offset > size {
        // The file shrank under the cursor (an operator pruned a runaway
        // log by hand): the stored position means nothing, restart.
        warnings.push(format!(
            "{}: truncated, cursor reset",
            display_safe(&path.display().to_string(), false)
        ));
        start = Cursor::zero();
    }
    use std::io::{Read, Seek, SeekFrom};
    file.seek(SeekFrom::Start(start.byte_offset))
        .map_err(|e| {
            format!(
                "cannot seek {}: {}",
                display_safe(&path.display().to_string(), false),
                display_safe(&e.to_string(), false)
            )
        })?;
    let mut buffer = Vec::new();
    file.read_to_end(&mut buffer).map_err(|e| {
        format!(
            "cannot read {}: {}",
            display_safe(&path.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })?;
    // Only a complete line counts; the tail after the last newline waits
    // for the append that finishes it.
    let complete = match buffer.iter().rposition(|b| *b == b'\n') {
        Some(last) => last + 1,
        None => 0,
    };
    let mut lines = Vec::new();
    let mut number = start.last_line + 1;
    for chunk in buffer[..complete].split_inclusive(|b| *b == b'\n') {
        let text = String::from_utf8_lossy(&chunk[..chunk.len() - 1])
            .trim_end_matches('\r')
            .to_string();
        let parsed = Json::parse(&text).ok();
        lines.push(InboxLine {
            number,
            text,
            parsed,
        });
        number += 1;
    }
    let end = Cursor {
        byte_offset: start.byte_offset + complete as u64,
        last_line: number - 1,
    };
    if options.persist {
        save_cursor(root, name, end)?;
    }
    let skipped = lines.iter().filter(|l| l.parsed.is_none()).count();
    Ok(Outcome {
        path: path.to_path_buf(),
        present: true,
        cursor: Some(end.encode()),
        lines,
        skipped,
        warnings,
    })
}

fn load_cursor(root: &Path, name: &str) -> (Cursor, Option<String>) {
    let path = cursor_path(root, name);
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (Cursor::zero(), None),
        Err(e) => {
            return (
                Cursor::zero(),
                Some(format!(
                    "cannot read {}: {}",
                    display_safe(&path.display().to_string(), false),
                    display_safe(&e.to_string(), false)
                )),
            )
        }
    };
    let parsed = Json::parse(&text)
        .ok()
        .filter(|value| value.as_object().is_some());
    let cursor = parsed.and_then(|value| {
        let obj = value.as_object()?;
        let field = |key: &str| {
            obj.iter()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v)
                .and_then(Json::as_u64)
        };
        Some(Cursor {
            byte_offset: field("byte_offset")?,
            last_line: field("last_line").unwrap_or(0),
        })
    });
    match cursor {
        Some(cursor) => (cursor, None),
        None => (
            Cursor::zero(),
            Some(format!(
                "{}: unreadable messages cursor, reading from the start",
                display_safe(&path.display().to_string(), false)
            )),
        ),
    }
}

fn save_cursor(root: &Path, name: &str, cursor: Cursor) -> Result<(), String> {
    registry::ensure_state(root)?;
    let path = cursor_path(root, name);
    let text = format!(
        "{{\n  \"byte_offset\": {},\n  \"last_line\": {}\n}}\n",
        cursor.byte_offset, cursor.last_line
    );
    atomic_write(&path, &text).map_err(|e| {
        format!(
            "cannot write {}: {}",
            display_safe(&path.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A temp dir that removes itself: a unit test that leaks a directory per
    /// run turns `/tmp` into a graveyard, and these run on every `cargo test`.
    struct TempRoot(PathBuf);

    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    impl std::ops::Deref for TempRoot {
        type Target = PathBuf;
        fn deref(&self) -> &PathBuf {
            &self.0
        }
    }

    fn temp_root(tag: &str) -> TempRoot {
        let dir = std::env::temp_dir().join(format!(
            "mx-messages-{}-{}-{}",
            tag,
            std::process::id(),
            crate::util::now_secs()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(registry::workers_dir(&dir)).unwrap();
        TempRoot(dir)
    }

    fn sample(name: &str) -> Worker {
        Worker {
            name: name.to_string(),
            harness: "omp".to_string(),
            task: format!("task for {name}"),
            dir: PathBuf::from("/tmp"),
            session: format!("mx-{name}"),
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
                since: Some(Cursor::zero()),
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
}
