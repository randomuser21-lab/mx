//! `mx worker capture`: read a worker's tmux pane, sanitized and (for a human)
//! trimmed of blank edges. `--json` refreshes the single record first so the
//! reported status matches the other surfaces.

use super::lifecycle::find_agent;
use super::named_in;
use super::{unknown_option, ArgCursor};
use crate::config::Config;
use crate::registry::{self, Worker};
use crate::tmux::Tmux;
use crate::util::{self, sanitize_terminal_text};
use crate::worker;
use crate::worker::refresh_statuses_once;
use std::path::Path;
pub(crate) fn cmd_capture(root: &Path, _tmux: &Tmux, args: &[String]) -> Result<i32, String> {
    // Options anywhere, the first remaining argument is the name: taking
    // `args[0]` made `mx capture --lines 100 NAME` read `--lines` as the
    // worker. A name may itself start with a dash (spawn accepts them), so an
    // option-looking argument is only rejected when no record carries it.
    // One listing, taken only if a dash-looking argument has to be checked (see
    // `named_in`): `capture NAME` still parses the store once, in `find_agent`.
    let mut listed: Option<Vec<Worker>> = None;
    let mut lines = 80usize;
    let mut json = false;
    let mut name: Option<&str> = None;
    let mut cursor = ArgCursor::new(args);
    while let Some(arg) = cursor.next() {
        match arg {
            "--json" if !named_in(&mut listed, root, arg) => {
                json = true;
            }
            "--lines" | "-n" if !named_in(&mut listed, root, arg) => {
                lines = cursor
                    .flag_value("--lines needs a number")?
                    .parse()
                    .ok()
                    .ok_or("--lines needs a number")?;
            }
            other if ArgCursor::looks_like_option(other) && !named_in(&mut listed, root, other) => {
                return Err(unknown_option(
                    "capture",
                    other,
                    "usage: mx worker capture NAME [--lines N] [--json]",
                ));
            }
            _ => {
                if name.is_some() {
                    return Err("mx capture takes one worker name".to_string());
                }
                name = Some(arg);
            }
        }
    }
    let name = name.ok_or("mx capture needs a worker name")?;
    let mut agent = find_agent(root, name)?;
    // `--json` reports `status`, so refresh this single record the way
    // `list --json` and `status` do; the stored status can be stale and the
    // two surfaces must not disagree. Gated on `json`: a plain capture is
    // read-only and must not drain maildrops, merge status channels, sweep
    // approvals or read panes (parity with `list --json`).
    if json {
        let cfg = Config::load(root).ok();
        // Same as `status`: the refresh is best-effort, its warning is
        // surfaced, not swallowed.
        let warning =
            refresh_statuses_once(root, cfg.as_ref(), std::slice::from_mut(&mut agent), false);
        if let Some(warning) = warning {
            crate::log::warning("capture", &warning);
        }
    }
    let target = worker::tmux_for(&agent);
    // remain-on-exit keeps the pane after the harness exits, and that final
    // output is exactly what an orchestrator wants to read.
    if !target.has_session(&agent.session) {
        return Err(format!(
            "worker `{0}` has no session; start it again with `mx worker restart {0}`, or every stopped worker with `mx restore`",
            util::display_safe(&agent.name, false)
        ));
    }
    let raw = target.capture(&agent.session, lines)?;
    // Sanitize into one buffer and trim the blank edges in place: the old
    // `lines().collect()` + repeated `Vec::remove(0)` reallocated and shifted
    // the whole vector once per leading blank line.
    let mut clean = sanitize_terminal_text(&raw);
    if !json {
        trim_blank_edges(&mut clean);
    }
    let clean = clean.trim_end();
    if json {
        println!(
            "{{\"name\":{},\"session\":{},\"status\":{},\"output\":{}}}",
            registry::json_string(&agent.name),
            registry::json_string(&agent.session),
            // `status_label`, not the raw record status: an idle worker reads
            // `waiting` here exactly as `mx worker list --json` reports it.
            registry::json_string(agent.status_label()),
            registry::json_string(clean)
        );
    } else {
        println!("{clean}");
    }
    Ok(0)
}

/// Drop leading and trailing blank lines in place, on one buffer.
///
/// Leading blanks are cut with a single `drain`, then the trailing blanks are
/// popped by shrinking the `String` to the end of its last non-blank line. The
/// old version collected a `Vec<&str>` and `remove(0)`d once per leading blank
/// line, shifting the whole tail on every iteration.
fn trim_blank_edges(text: &mut String) {
    let mut start = 0usize;
    for line in text.split('\n') {
        if !line.trim().is_empty() {
            break;
        }
        start += line.len() + 1;
    }
    // A buffer that is nothing but blanks has no trailing newline to account
    // for: `start` can be one past the end.
    text.drain(..start.min(text.len()));
    // Walk back over the trailing blank lines. `split` yields a final empty
    // piece for a trailing newline, so the newline after the last kept line is
    // removed with the blank line that follows it. That empty piece makes
    // `line_start == end`, which must consume the newline or the loop would
    // never shrink.
    let mut end = text.len();
    while end > 0 {
        let line_start = text[..end].rfind('\n').map_or(0, |p| p + 1);
        if line_start == end {
            end -= 1;
            continue;
        }
        if !text[line_start..end].trim().is_empty() {
            break;
        }
        end = line_start;
    }
    text.truncate(end);
}
