//! `mx worker watch`: stream worker lifecycle events as NDJSON.
//!
//! Every tick refreshes statuses (so a harness that exits without calling
//! `submit-result` still produces a `worker.finished` event from the synthetic
//! `exited` state), then drains the persisted event log after the caller's
//! cursor. `--since` starts from an earlier sequence number or unix timestamp
//! instead of the current end of the log; `--any` returns as soon as the first
//! matching worker finishes.

use super::{ArgCursor, unknown_option};
use crate::config::Config;
use crate::events::{self, Event};
use crate::registry;
use crate::util::display_safe;
use crate::worker;
use std::io::Write;
use std::path::Path;
use std::time::Duration;

const USAGE: &str = "usage: mx worker watch [NAME...] [--all] [--json] [--any] [--since SEQ|TIMESTAMP]";

pub(crate) fn cmd_watch(root: &Path, cfg: &Config, args: &[String]) -> Result<i32, String> {
    let mut names: Vec<String> = Vec::new();
    let mut all = false;
    let mut json = false;
    let mut any = false;
    let mut since: Option<u64> = None;
    let mut cursor = ArgCursor::new(args);
    while let Some(arg) = cursor.next() {
        match arg {
            "--all" => all = true,
            "--json" => json = true,
            "--any" => any = true,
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
    let (mut last_seq, ts_min) = match since {
        // A value this large is a unix timestamp in seconds rather than a
        // sequence number, which starts at 1 and only grows with the log.
        Some(value) if value >= 1_000_000_000 => (0, Some(value)),
        Some(value) => (value, None),
        None => (events::last_seq(root), None),
    };

    let mut prev: Option<registry::Listing> = None;
    loop {
        let registry::Listing {
            pass,
            mut workers,
            ..
        } = registry::list_snapshot(root, prev.take())?;
        let _ = worker::refresh_statuses_full(root, Some(cfg), &mut workers, true);

        let batch = events::events_after(root, last_seq);
        if !batch.is_empty() {
            let stdout = std::io::stdout();
            let mut out = stdout.lock();
            for event in batch {
                last_seq = last_seq.max(event.seq);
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
                if any && event.kind == "worker.finished" {
                    return Ok(0);
                }
            }
        }

        prev = Some(registry::Listing {
            pass,
            steady: false,
            workers,
        });
        std::thread::sleep(Duration::from_millis(300));
    }
}

fn print_event_human<W: Write>(out: &mut W, event: &Event) -> std::io::Result<()> {
    let report = if event.report.is_empty() {
        String::new()
    } else {
        format!("  {}", display_safe(&event.report, false))
    };
    let exit = event
        .exit_code
        .map(|code| format!(" exit={code}"))
        .unwrap_or_default();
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
