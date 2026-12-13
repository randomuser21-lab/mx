//! The machine-wide feedback box: `report` is what agents call, `list`, `path`
//! and `prune` are for the human collecting the reports. `report` stays ungated
//! so a worker can always say its harness is broken.

use super::caller::caller_name;
use super::write_json_array;
use super::{unknown_option, ArgCursor};
use crate::vocabulary::help::FEEDBACK_HELP;
use crate::registry;
use crate::util::{self, shorten_path};
use std::io::Write;
use std::path::Path;

/// The machine-wide feedback box. `report` is the command agents and workers
/// run to file a report; `list`, `path` and `prune` are for the human
/// collecting it.
pub(crate) fn cmd_feedback(root: &Path, args: &[String]) -> Result<i32, String> {
    let mut cursor = ArgCursor::new(args);
    let Some(sub) = cursor.next() else {
        print!("{FEEDBACK_HELP}");
        return Ok(0);
    };
    let tail = cursor.rest();
    // `report` stays ungated on purpose: a worker with no mx tools must still
    // be able to say that its harness is broken. Deleting from the same box is
    // the opposite: it is one machine-wide file shared by every project, so
    // only the session that owns the box may rewrite it.
    if sub == "prune" && caller_name(root).is_some() {
        return Err(
            "only the orchestrator prunes the feedback box; a worker reports with `mx feedback report`"
                .to_string(),
        );
    }
    // SEC-02: `list`/`path` read the same machine-wide box prune rewrites,
    // so they carry the same gate. The box is human-only collection; a
    // worker (restricted or not) reports into it and never reads it back.
    // `report` above stays ungated on purpose.
    if matches!(sub, "list" | "ls" | "path") && caller_name(root).is_some() {
        return Err(
            "only the orchestrator reads the feedback box; a worker reports with `mx feedback report`"
                .to_string(),
        );
    }
    match sub {
        "report" | "submit" => {
            let mut feedback: Option<String> = None;
            let mut context = String::new();
            let mut from_stdin = false;
            let mut cursor = ArgCursor::new(tail);
            while let Some(arg) = cursor.next() {
                match arg {
                    "--feedback" | "--message" => {
                        feedback = Some(
                            cursor
                                .flag_value("mx feedback report --feedback needs text")?
                                .clone(),
                        );
                    }
                    "--context" => {
                        context.clone_from(
                            cursor.flag_value("mx feedback report --context needs text")?,
                        );
                    }
                    "--stdin" => {
                        from_stdin = true;
                    }
                    other => {
                        return Err(unknown_option(
                            "feedback report",
                            other,
                            "mx feedback report --feedback TEXT [--context TEXT] [--stdin]",
                        ));
                    }
                }
            }
            // CLI-05: --stdin used to overwrite --feedback in silence.
            // Two answers to "where is the text" is an explicit error,
            // raised before stdin is consumed.
            if from_stdin && feedback.is_some() {
                return Err(
                    "mx feedback report --stdin and --feedback are exclusive: pass the text with only one of them"
                        .to_string(),
                );
            }
            if from_stdin {
                let mut text = String::new();
                std::io::Read::read_to_string(&mut std::io::stdin(), &mut text)
                    .map_err(|e| format!("cannot read feedback from stdin: {e}"))?;
                feedback = Some(text);
            }
            let feedback = feedback.ok_or(
                "mx feedback report needs --feedback TEXT (or --stdin); see `mx feedback --help`",
            )?;
            if feedback.trim().is_empty() {
                return Err("feedback must not be empty".to_string());
            }
            let file = crate::feedback::path();
            let entry = crate::feedback::new(root, &feedback, &context);
            crate::feedback::append(&file, &entry)?;
            println!(
                "Feedback saved to {}. Thanks — it is kept on this machine, not in the project.",
                util::display_safe(&file.display().to_string(), false)
            );
            Ok(0)
        }
        "list" | "ls" => {
            let mut json = false;
            let mut limit: Option<usize> = None;
            // The box is machine-wide and every entry records the project it
            // was filed from, but nothing could select on it: cleaning up the
            // reports of one project meant reading the JSON by hand.
            let mut project: Option<String> = None;
            let mut cursor = ArgCursor::new(tail);
            while let Some(arg) = cursor.next() {
                match arg {
                    "--json" => {
                        json = true;
                    }
                    "--limit" => {
                        let value = cursor.flag_value("mx feedback list --limit needs a number")?;
                        let parsed: usize = value.parse().map_err(|_| {
                            format!(
                                "invalid --limit `{}`; expected a positive integer",
                                util::display_safe(value, false)
                            )
                        })?;
                        // CLI-05: 0 parses fine but is not positive.
                        if parsed == 0 {
                            return Err(format!(
                                "invalid --limit `{}`; expected a positive integer",
                                util::display_safe(value, false)
                            ));
                        }
                        limit = Some(parsed);
                    }
                    // Not `--root`: that is a global option (the project root), stripped
                    // before dispatch, so a filter with that name never ran.
                    "--project" => {
                        let value = cursor
                            .flag_value("mx feedback list --project needs a directory")?;
                        project = Some(value.clone());
                    }
                    other => {
                        return Err(unknown_option(
                            "feedback list",
                            other,
                            "mx feedback list [--json] [--limit N] [--project DIR]",
                        ));
                    }
                }
            }
            let mut entries = crate::feedback::read(&crate::feedback::path());
            if let Some(root) = project.as_deref() {
                entries.retain(|entry| entry_root_matches(&entry.root, root));
            }
            if let Some(limit) = limit {
                if entries.len() > limit {
                    let from = entries.len() - limit;
                    entries.drain(..from);
                }
            }
            if json {
                let stdout = std::io::stdout();
                let mut out = std::io::BufWriter::new(stdout.lock());
                write_json_array(&mut out, &entries, |w, entry| {
                    write!(w, "{}", entry.to_json_line())
                })
                .map_err(|e| e.to_string())?;
                writeln!(out).map_err(|e| e.to_string())?;
                out.flush().map_err(|e| e.to_string())?;
            } else if entries.is_empty() {
                println!(
                    "No feedback yet. Agents can report with\n`mx feedback report --feedback TEXT --context TEXT`."
                );
            } else {
                for entry in &entries {
                    print!("{}", entry.display());
                    println!();
                }
            }
            Ok(0)
        }
        "path" => {
            // Strict tail: `path` takes no argument, so an extra token is a
            // typo to name rather than something to swallow while the command
            // prints the path as if the invocation had been clean.
            if let Some(extra) = tail.first() {
                return Err(format!(
                    "unexpected argument `{}`\n\n  usage: mx feedback path",
                    util::display_safe(extra, false)
                ));
            }
            println!(
                "{}",
                util::display_safe(&crate::feedback::path().display().to_string(), false)
            );
            Ok(0)
        }
        "prune" => cmd_feedback_prune(tail),
        other => Err(format!(
            "unknown feedback subcommand `{}`{}\n\n  mx feedback report|list|prune|path",
            util::display_safe(other, false),
            crate::commands::subcommand_suggestion("feedback", other)
        )),
    }
}

/// Two project roots name the same project when they resolve to the same
/// directory. An entry stores the root the filing process saw, so `/tmp/x`,
/// `/tmp/x/` and a relative spelling of the same directory are one project; a
/// string compare would report "no report from that project" about its own
/// reports.
fn entry_root_matches(entry_root: &str, wanted: &str) -> bool {
    let norm = |path: &str| {
        std::fs::canonicalize(path)
            .unwrap_or_else(|_| std::path::PathBuf::from(path.trim_end_matches('/')))
    };
    norm(entry_root) == norm(wanted)
}

/// `mx feedback prune [--before DATE] [--worker NAME] [--project DIR] [--dry-run] [--json]`.
///
/// The box is append-only by design and machine-wide, so it only grows: a
/// report that has been dealt with has no way out except a hand-edited file.
/// A prune is the same box with the named reports removed, rewritten through
/// `feedback::prune` in one atomic step.
///
/// At least one filter is required. A prune with no filter would mean "empty
/// the box", which is one typo away from deleting the machine's whole history,
/// and the command refuses rather than guess. Filters combine as a filter on
/// the same report: `--before DATE` selects what is older than DATE,
/// `--worker NAME` what one worker filed, and together they mean "that worker's
/// old reports".
fn cmd_feedback_prune(tail: &[String]) -> Result<i32, String> {
    let mut before: Option<u64> = None;
    let mut worker: Option<String> = None;
    let mut project: Option<String> = None;
    let mut dry_run = false;
    let mut json = false;
    let mut cursor = ArgCursor::new(tail);
    while let Some(arg) = cursor.next() {
        match arg {
            "--before" => {
                let value = cursor.flag_value("mx feedback prune --before needs a date")?;
                before = Some(crate::feedback::parse_timestamp(value).ok_or_else(|| {
                    format!(
                        "invalid --before `{}`; expected YYYY-MM-DD or an RFC 3339 stamp (2026-11-22T17:16:26Z)",
                        util::display_safe(value, false)
                    )
                })?);
            }
            "--worker" => {
                worker = Some(
                    cursor
                        .flag_value("mx feedback prune --worker needs a name")?
                        .clone(),
                );
            }
            "--project" => {
                let value = cursor
                    .flag_value("mx feedback prune --project needs a directory")?;
                project = Some(value.clone());
            }
            "--dry-run" => {
                dry_run = true;
            }
            "--json" => {
                json = true;
            }
            other => {
                return Err(unknown_option(
                    "feedback prune",
                    other,
                    "usage: mx feedback prune (--before DATE | --worker NAME | --project DIR) [--dry-run] [--json]",
                ));
            }
        }
    }
    if before.is_none() && worker.is_none() && project.is_none() {
        return Err(
            "mx feedback prune needs --before DATE, --worker NAME or --project DIR".to_string(),
        );
    }
    // `--worker ""` is a filter, and it matches every report an orchestrator
    // filed (their worker field is empty), so it emptied the whole box through
    // the one path that refuses "no filter". An empty name is not a name.
    if worker.as_deref().is_some_and(|name| name.trim().is_empty()) {
        return Err(
            "mx feedback prune --worker needs a name: an empty name matches every report filed from a shell, which would empty the box; use --before DATE to prune by age"
                .to_string(),
        );
    }
    // The predicate is the drop set, so two filters narrow each other: a
    // report survives when it fails either one.
    let doomed = |entry: &crate::feedback::Entry| {
        before.is_none_or(|limit| entry.ts < limit)
            && worker
                .as_deref()
                .is_none_or(|name| entry.worker == name)
            && project
                .as_deref()
                .is_none_or(|root| entry_root_matches(&entry.root, root))
    };
    let file = crate::feedback::path();
    if dry_run {
        let entries = crate::feedback::read(&file);
        let dropped: Vec<&crate::feedback::Entry> =
            entries.iter().filter(|entry| doomed(entry)).collect();
        for entry in &dropped {
            if json {
                continue;
            }
            println!(
                "would drop {}  worker={}  {}",
                crate::log::iso8601(entry.ts),
                util::display_safe(&entry.worker, false),
                summarize(&entry.feedback)
            );
        }
        if json {
            println!(
                "{{\"kept\":{},\"dropped\":{},\"path\":{}}}",
                entries.len() - dropped.len(),
                dropped.len(),
                registry::json_string(&file.display().to_string())
            );
        } else {
            println!(
                "would prune {} of {} reports (dry run, nothing written)",
                dropped.len(),
                entries.len()
            );
            println!("{}", util::display_safe(&file.display().to_string(), false));
        }
        return Ok(0);
    }
    let (kept, dropped) = crate::feedback::prune(&file, |entry| !doomed(entry))?;
    let total = kept + dropped;
    if json {
        println!(
            "{{\"kept\":{kept},\"dropped\":{dropped},\"path\":{}}}",
            registry::json_string(&file.display().to_string())
        );
    } else {
        println!("pruned {dropped} of {total} reports");
        println!("{}", util::display_safe(&file.display().to_string(), false));
    }
    Ok(0)
}

/// One line of a report for `--dry-run`: the first line of the feedback, cut to
/// the width of a terminal line.
fn summarize(text: &str) -> String {
    shorten_path(
        &util::display_safe(text.lines().next().unwrap_or("").trim(), false),
        70,
    )
}
