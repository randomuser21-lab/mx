//! `mx worker watch`: stream worker lifecycle events as NDJSON.
//!
//! Every tick refreshes statuses (so a harness that exits without calling
//! `submit-result` still produces a `worker.finished` event from the synthetic
//! `exited` state), then reads what was appended to the event log since the last
//! one. `--since` starts from an earlier sequence number or unix timestamp
//! instead of the current end of the log.

use super::{unknown_option, ArgCursor};
use crate::config::Config;
use crate::registry;
use crate::registry::events::{self, Event, Position};
use crate::util::display_safe;
use crate::worker::{self, PaneCheck};
use std::io::Write;
use std::path::Path;
use std::time::Duration;

const USAGE: &str = "usage: mx worker watch [NAME...] [--all] [--json] [--since SEQ|TIMESTAMP]";

pub(crate) fn cmd_watch(root: &Path, cfg: &Config, args: &[String]) -> Result<i32, String> {
    let mut names: Vec<String> = Vec::new();
    let mut all = false;
    let mut json = false;
    let mut since: Option<u64> = None;
    let mut cursor = ArgCursor::new(args);
    while let Some(arg) = cursor.next() {
        match arg {
            "--all" => all = true,
            "--json" => json = true,
            "--since" => {
                let raw = cursor.flag_value("--since needs a sequence number or unix timestamp")?;
                let value = raw.parse::<u64>().map_err(|_| {
                    format!(
                        "invalid --since `{}`: use a sequence number or a unix timestamp\n\n  {USAGE}",
                        display_safe(raw, false)
                    )
                })?;
                since = Some(value);
            }
            other if ArgCursor::looks_like_option(other) => {
                return Err(unknown_option("watch", other, USAGE));
            }
            other => names.push(other.to_string()),
        }
    }
    if all && !names.is_empty() {
        return Err(format!(
            "--all cannot be combined with worker names\n\n  {USAGE}"
        ));
    }
    let (mut position, ts_min) = match since {
        // A value this large is a unix timestamp in seconds rather than a
        // sequence number, which starts at 1 and only grows with the log.
        Some(value) if value >= 1_000_000_000 => (Position::after(0), Some(value)),
        Some(value) => (Position::after(value), None),
        None => (events::end_of_log(root), None),
    };
    // What the first read has to answer: does it hold everything asked for, and
    // is every name one that exists?
    let mut start = Some(position.seq);

    let mut prev: Option<registry::Listing> = None;
    let mut idle_ticks: u32 = 0;
    loop {
        let registry::Listing {
            pass, mut workers, ..
        } = registry::list_snapshot(root, prev.take())?;
        let check = |w: &registry::Worker| {
            if names.is_empty() || names.iter().any(|n| **n == *w.name) {
                PaneCheck::Turns
            } else {
                PaneCheck::Skip
            }
        };
        let _ = worker::refresh_statuses_checking(root, Some(cfg), &mut workers, true, &check);

        let batch = events::read_since(root, &mut position);
        if let Some(from) = start.take() {
            check_names(root, &names, &workers, &batch)?;
            if let Some(note) = missing_events(from, ts_min, &batch, events::end_of_log(root).seq) {
                crate::log::warning("watch", &note);
            }
        }
        if batch.is_empty() {
            idle_ticks = idle_ticks.saturating_add(1);
        } else {
            idle_ticks = 0;
            let stdout = std::io::stdout();
            let mut out = stdout.lock();
            for event in batch {
                if ts_min.is_some_and(|min| event.ts < min) {
                    continue;
                }
                if !names.is_empty() && !names.iter().any(|n| n == &event.name) {
                    continue;
                }
                if json {
                    writeln!(out, "{}", event.raw).map_err(|e| e.to_string())?;
                } else {
                    print_event_human(&mut out, &event).map_err(|e| e.to_string())?;
                }
                out.flush().map_err(|e| e.to_string())?;
            }
        }

        prev = Some(registry::Listing {
            pass,
            steady: false,
            workers,
        });
        std::thread::sleep(pause(idle_ticks));
    }
}

/// The pause after `idle_ticks` looks in a row that found no event. Each look
/// is a registry pass and a tmux fork, so a quiet project is looked at less
/// often, but never later than a second after an event.
fn pause(idle_ticks: u32) -> Duration {
    Duration::from_millis(match idle_ticks {
        0..=4 => 300,
        5..=9 => 600,
        _ => 1000,
    })
}

/// Refuse a name nobody has: such a watch would stay silent for ever. A worker
/// that is gone but still has events in the replay is one that existed.
fn check_names(
    root: &Path,
    names: &[String],
    workers: &[registry::Worker],
    replay: &[Event],
) -> Result<(), String> {
    let dir = registry::workers_dir(root);
    let unknown: Vec<String> = names
        .iter()
        .filter(|name| {
            !workers.iter().any(|w| *w.name == **name)
                && !replay.iter().any(|event| event.name == **name)
                && !registry::may_have_record(&dir, &registry::file_stem(name))
        })
        .cloned()
        .collect();
    if unknown.is_empty() {
        Ok(())
    } else {
        Err(worker::unknown_wait_error(&unknown))
    }
}

/// Say that a replay from event `from` (or time `ts_min`) is not whole: the log
/// keeps its last two files only.
fn missing_events(from: u64, ts_min: Option<u64>, replay: &[Event], last: u64) -> Option<String> {
    if from > last {
        return Some(format!(
            "the log ends at event {last}; nothing is printed before event {}",
            from + 1
        ));
    }
    let first = replay.first()?;
    (first.seq > from + 1 && ts_min.is_none_or(|min| first.ts > min)).then(|| {
        format!(
            "the log starts at event {} now; the events before it are not replayed",
            first.seq
        )
    })
}

fn print_event_human<W: Write>(out: &mut W, event: &Event) -> std::io::Result<()> {
    let report = if event.report.is_empty() {
        String::new()
    } else {
        format!("  {}", display_safe(&event.report, false))
    };
    let exit = event
        .exit_code
        .map_or_default(|code| format!(" exit={code}"));
    writeln!(
        out,
        "{} {} {} {}{}{}",
        event.ts,
        display_safe(&event.kind, false),
        display_safe(&event.name, false),
        display_safe(&event.status, false),
        exit,
        report
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_replay_that_is_not_whole_says_so() {
        let root = crate::util::TempRoot::new("watch-gap");
        let dir = crate::util::project_state_dir(&root);
        std::fs::create_dir_all(&dir).unwrap();
        let log = "{\"seq\":7,\"ts\":70}\n{\"seq\":8,\"ts\":80}\n";
        std::fs::write(dir.join("events.jsonl"), log).unwrap();
        let replay = |from| events::read_since(&root, &mut Position::after(from));
        let gap = |from, ts_min| missing_events(from, ts_min, &replay(from), 8).is_some();
        assert!(gap(3, None));
        assert!(!gap(6, None));
        assert!(!gap(8, None));
        assert!(gap(9, None));
        assert!(gap(0, Some(60)));
        assert!(!gap(0, Some(75)));
    }
}
