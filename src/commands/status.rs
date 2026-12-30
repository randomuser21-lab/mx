//! `mx worker status` and `mx worker submit-result`: reading and writing a
//! record's state, and recording a structured result (outbox line first, then
//! the status, so a reported worker always has a result to read).

use super::named_in;
use super::ArgCursor;
use crate::config::Config;
use crate::inbox;
use crate::registry::{self, Worker};
use crate::util::{self, human_age};
use crate::worker::refresh_statuses_once;
use crate::worker::{self, Caller};
use std::fmt::Write as _;
use std::path::Path;
// The status vocabulary has one definition, in `registry::record`. The
// self-write shorthand below parses a *writable* state, so it reads
// `SETTABLE_STATUSES`, not the wider persisted list: `killed` is a status a
// record can carry but never one a worker may set, and accepting it here
// turned a read of a worker literally named `killed` into a refused write.
use crate::registry::result::{bounded_report, Stamp, MAX_REPORT};
use crate::registry::SETTABLE_STATUSES;

/// Most bytes of paths on one result line. With the two texts it keeps the line
/// well under what one inbox read returns.
const MAX_PATHS: usize = 256 << 10;

/// The usage of `mx worker status`, printed for the shapes that are still
/// ambiguous: no argument from the orchestrator, or an option in a positional
/// slot.
pub(crate) const STATUS_USAGE: &str = "usage: mx worker status NAME (read) | mx worker status NAME STATE (write) | inside a worker: mx worker status [STATE]";

const USAGE: &str = "usage: mx worker submit-result [--ok|--fail|--error] [--summary TEXT] [--files A,B] [--blocked TEXT] [--artifact PATH] [--stdin] [NAME]";

/// Append one `--files` value: a comma list, repeatable, so `--files a,b` and
/// `--files a --files b` and `--files=a` all mean the same three-or-two paths.
fn push_files(files: &mut Vec<String>, value: &str) {
    for path in value.split(',').map(str::trim).filter(|f| !f.is_empty()) {
        files.push(path.to_string());
    }
}
/// Print one worker's state, its harness, and — when something is wrong — the
/// liveness the record already carries. Refreshing that one record first is
/// what makes the line true in a fresh process instead of `unknown`.
fn print_status(root: &Path, name: &str) -> Result<i32, String> {
    let record = registry::find(root, name)?.ok_or_else(|| {
        format!(
            "unknown worker `{}`; {}",
            util::display_safe(name, false),
            crate::identity::LIST_HINT
        )
    })?;
    let mut workers = [record];
    // The same config `list` reads. A broken one must not hide the record.
    let cfg = Config::load(root).ok();
    // A tmux failure degrades the line, it does not fail it: the refresh
    // already synthesizes `exited`/unknown from what it could see, and the
    // warning is printed and logged rather than dropped.
    let warning = refresh_statuses_once(root, cfg.as_ref(), &mut workers, false);
    if let Some(warning) = warning {
        crate::log::warning("status", &warning);
    }
    let worker = &workers[0];
    let mut line = format!(
        "{} {} ({} old), harness {}",
        util::display_safe(&worker.name, false),
        util::display_safe(worker.status_label(), false),
        human_age(worker.updated),
        util::display_safe(&worker.harness, false)
    );
    // `ok` is the quiet case and says nothing: a healthy worker must not read
    // like a warning. The health is the only thing that tells a wedged harness
    // (status still `running`) from a working one.
    match &worker.health {
        worker::Health::Ok => {}
        worker::Health::Stalled => match worker.last_output_secs {
            Some(secs) => {
                let _ = write!(line, ", health stalled (no output for {secs}s)");
            }
            None => line.push_str(", health stalled"),
        },
        worker::Health::Error(reason) => {
            let _ = write!(
                line,
                ", health error ({})",
                util::display_safe(reason, false)
            );
        }
        worker::Health::Unknown => line.push_str(", health unknown"),
    }
    println!("{line}");
    Ok(0)
}

/// `mx worker status NAME STATE` writes; `mx worker status NAME` reads.
///
/// One positional argument is ambiguous on purpose: from inside a worker a
/// state word is the self-write shorthand (`mx worker status done`), so a
/// worker literally named `done` cannot be read with one argument — the price
/// of the shorthand is `mx worker list --json` for that case.
pub(crate) fn cmd_status(root: &Path, args: &[String]) -> Result<i32, String> {
    // An option in a positional slot is a usage mistake, not a status value:
    // `mx worker status NAME --json` used to reach `set_status` and come back
    // as "invalid status `--json`", which reads as if the flag had been
    // understood and only its value was wrong. Say what the flag is instead.
    // A worker name may itself start with dashes - spawn accepts them and
    // `kill` supports them on purpose - so an option-looking argument is only
    // rejected when no record carries that exact name.
    // The listing behind `named_in` is taken only when an option-looking
    // argument actually appears, so the common `status NAME` reads it once.
    let mut listed: Option<Vec<Worker>> = None;
    let mut positionals: Vec<String> = Vec::new();
    let mut cursor = ArgCursor::new(args);
    while let Some(arg) = cursor.next() {
        if ArgCursor::looks_like_option(arg) && arg.len() > 1 && !named_in(&mut listed, root, arg) {
            return Err(format!(
                "`{}` is an option, not a worker name or a status\n\n{}",
                util::display_safe(arg, false),
                STATUS_USAGE
            ));
        }
        positionals.push(arg.to_string());
    }
    // The self-write shorthand and the no-argument read name the resolved
    // caller (pane first, SPEC-02), never `MX_AGENT`/`MX_WORKER` from the
    // environment alone: a spoofed env name must not write another
    // worker's status (ID-06).
    let caller = worker::resolve_caller(root);
    let resolved_agent = caller.effective_worker_name(root);
    // `self_write` records the shorthand form: the caller wrote its own record
    // with a bare state word. That is a state write, not a completion, so it
    // gets one hint towards the one completion protocol - and keeps exit 0,
    // because the write itself did happen.
    let (write, self_write) = match (
        positionals.first(),
        positionals.get(1),
        resolved_agent.as_deref(),
    ) {
        (Some(a), Some(s), _) if positionals.len() == 2 => (Some((a.clone(), s.clone())), false),
        (Some(s), None, Some(a)) if SETTABLE_STATUSES.contains(&s.as_str()) => {
            (Some((a.to_string(), s.clone())), true)
        }
        _ => (None, false),
    };
    let Some((name, status)) = write else {
        match positionals.len() {
            // Inside a worker the natural default is its own record, the same
            // way `inbox` defaults to its own outbox.
            0 => match resolved_agent.as_deref() {
                Some(agent) => return print_status(root, agent),
                None => return Err(STATUS_USAGE.to_string()),
            },
            1 => return print_status(root, &positionals[0]),
            _ => return Err(STATUS_USAGE.to_string()),
        }
    };
    let agent = worker::set_status(root, &name, &status)?;
    // Only the persisted record may be affirmed: when `set_status` could
    // only queue the report in the status channel (a read-only caller),
    // the returned record already carries the requested status in memory
    // while the host merge may still refuse it. Re-read the record and
    // say "queued" until the merge has actually landed.
    match registry::find(root, &name) {
        Ok(Some(record)) if &*record.status == status.as_str() => {
            println!(
                "{} {}",
                util::display_safe(&record.name, false),
                util::display_safe(&record.status, false)
            );
        }
        Ok(Some(record)) => {
            println!(
                "{} {} queued (record still {})",
                util::display_safe(&agent.name, false),
                util::display_safe(&agent.status, false),
                util::display_safe(&record.status, false)
            );
        }
        _ => {
            println!(
                "{} {} queued (record not yet updated)",
                util::display_safe(&agent.name, false),
                util::display_safe(&agent.status, false)
            );
        }
    }
    // A worker that wrote its own `done` has not reported anything: no outbox
    // line exists, so its parent's wait returns with an empty inbox. Say once
    // how to finish properly instead of failing a write that already landed.
    if self_write && status == "done" {
        println!("recorded; to report a result use `mx worker submit-result`");
    }
    Ok(0)
}

/// The `ok` value carried by `--ok=` / `--fail=`: only `true` and `false`
/// (any case), and `--fail` is the negation of its value.
///
/// A bad value is refused by name. Falling through to "unknown option" would
/// blame the flag for a value the caller got wrong.
pub(crate) fn submit_ok_value(arg: &str, flag: &str) -> Result<bool, String> {
    let value = &arg[flag.len() + 1..];
    let value = if value.eq_ignore_ascii_case("true") {
        true
    } else if value.eq_ignore_ascii_case("false") {
        false
    } else {
        return Err(format!(
            "`{}` takes true or false, not `{}`\n\n{USAGE}",
            flag,
            util::display_safe(value, false)
        ));
    };
    Ok(if flag == "--fail" { !value } else { value })
}

/// A pointer is trimmed, must not be empty, and must stay a pointer.
///
/// The length cap is what keeps a prose body out of the channel: past it the
/// caller wrote the report into the line instead of into a file.
fn check_artifact(value: &str) -> Result<String, String> {
    let value = value.trim();
    if value.is_empty() {
        return Err("--artifact needs a path".to_string());
    }
    if value.len() > inbox::MAX_ARTIFACT {
        return Err(format!(
            "--artifact path is longer than {} bytes: {}",
            inbox::MAX_ARTIFACT,
            util::display_safe(value, false)
        ));
    }
    Ok(value.to_string())
}
/// Text for one field of a result line: on one line, and no longer than what
/// every reader can take.
fn report_field(text: &str, flag: &str) -> String {
    let text = fold_lines(text);
    if text.len() > MAX_REPORT {
        crate::log::warning(
            "submit-result",
            &format!(
                "{flag} is {} bytes long; only its first {MAX_REPORT} are recorded. Write a long report to a file and pass it with --artifact",
                text.len()
            ),
        );
    }
    bounded_report(&text).into_owned()
}

struct SubmitArgs {
    name: Option<String>,
    ok: bool,
    summary: Option<String>,
    files: Vec<String>,
    artifact: Vec<String>,
    blocked: Option<String>,
}

/// The options of `submit-result`, with the summary read from stdin when
/// `--stdin` asks for it.
fn parse_submit_args(args: &[String]) -> Result<SubmitArgs, String> {
    let mut name: Option<String> = None;
    let mut ok = true;
    let mut summary: Option<String> = None;
    let mut files: Vec<String> = Vec::new();
    let mut artifact: Vec<String> = Vec::new();
    let mut blocked: Option<String> = None;
    let mut from_stdin = false;
    let mut cursor = ArgCursor::new(args);
    while let Some(arg) = cursor.next() {
        match arg {
            "--ok" => {
                ok = true;
            }
            "--fail" | "--error" => {
                ok = false;
            }
            // The boolean form: a harness that always passes the flag spells
            // "this went fine" as `--fail=false`. Rejecting it as an unknown
            // option blamed the flag for a value it never saw.
            other if other.starts_with("--fail=") => {
                ok = submit_ok_value(other, "--fail")?;
            }
            other if other.starts_with("--ok=") => {
                ok = submit_ok_value(other, "--ok")?;
            }
            "--stdin" => {
                from_stdin = true;
            }
            "--summary" => {
                summary = Some(cursor.flag_value("--summary needs text")?.clone());
            }
            // `--files` carries paths, so it takes the shape `--artifact`
            // already has: repeatable, `--files=a`, and a comma list in one
            // value. Two path flags that disagreed about how to carry several
            // paths was a trap: a repeat silently dropped the earlier value.
            "--files" => {
                let value = cursor.flag_value("--files needs a list")?;
                push_files(&mut files, value);
            }
            other if other.starts_with("--files=") => {
                push_files(&mut files, &other["--files=".len()..]);
            }
            "--blocked" => {
                blocked = Some(cursor.flag_value("--blocked needs text")?.clone());
            }
            "--artifact" => {
                let value = cursor.flag_value("--artifact needs a path")?;
                artifact.push(check_artifact(value)?);
            }
            other if other.starts_with("--artifact=") => {
                artifact.push(check_artifact(&other["--artifact=".len()..])?);
            }
            other if ArgCursor::looks_like_option(other) => {
                // `unknown_option` indents its hint by two spaces; this
                // refusal prints `USAGE` flush-left, as before, so it
                // keeps its exact format string.
                return Err(format!(
                    "unknown submit-result option `{}`\n\n{}",
                    util::display_safe(other, false),
                    USAGE
                ));
            }
            other => {
                if name.is_some() {
                    // The name is the target, and inside a worker it is
                    // already known: a second positional is almost always a
                    // caller that did not know it should pass none at all.
                    return Err(format!(
                        "mx worker submit-result takes at most one worker name, not two; from inside a worker pass none — your resolved worker identity names the caller\n\n{USAGE}"
                    ));
                }
                name = Some(other.to_string());
            }
        }
    }
    if from_stdin && summary.is_some() {
        return Err("--stdin and --summary both give the summary; use one".to_string());
    }
    if from_stdin {
        let mut text = String::new();
        std::io::Read::read_to_string(&mut std::io::stdin(), &mut text)
            .map_err(|e| format!("cannot read stdin: {e}"))?;
        summary = Some(text.trim().to_string());
    }
    Ok(SubmitArgs {
        name,
        ok,
        summary,
        files,
        artifact,
        blocked,
    })
}

/// The completion channel is always open, so it must not become a way to
/// write another worker's record. A caller with a record may submit only
/// its own result; the orchestrator has no record and may name one.
fn check_submitter(
    caller: &Caller,
    resolved_agent: Option<&str>,
    name: &str,
) -> Result<(), String> {
    match caller {
        Caller::PaneWithoutRecord { session, .. } => {
            return Err(format!(
                "this process runs on tmux pane `{}` but has no worker record; it may not submit a result",
                util::display_safe(session, false)
            ));
        }
        Caller::Worker { .. } | Caller::NoTty { env_name: Some(_) } => {
            let Some(agent) = resolved_agent else {
                let claimed = caller.claimed_name().unwrap_or_default();
                return Err(format!(
                    "worker `{}` has no worker record; it may not submit a result",
                    util::display_safe(claimed, false)
                ));
            };
            if agent != name {
                return Err(format!(
                    "worker `{}` may only submit its own result (not `{}`)",
                    util::display_safe(agent, false),
                    util::display_safe(name, false)
                ));
            }
        }
        Caller::Orchestrator | Caller::NoTty { env_name: None } => {}
    }
    Ok(())
}

/// `mx worker submit-result`: record a structured result and set the status.
///
/// Two writes, in this order: the outbox line first, then the status. A
/// status without a line would make `mx worker wait` return a worker whose
/// result a parent can never read. A line without a status is only a line
/// more: when the record refuses the transition, the result is kept and the
/// command fails saying that the status did not change. The status is only
/// printed once the persisted record carries it, or reported as queued when
/// `set_status` could only queue it in the status channel.
///
/// Exit code (CLI-04): 0 when the recorded result is `--ok`, 1 when it is
/// `--fail`/`--error`. The command itself succeeded in both cases -- the
/// line is written and the status set before returning -- but the exit
/// code reports the *task* outcome, aligned with the sibling commands:
/// `broadcast` exits 1 when nothing was delivered, `spawn-team` exits 1
/// on a partial team, `worker wait` exits 1 on timeout/incomplete, and
/// `doctor` exits 1 (via `Err`) when it found problems. A caller that
/// only checks `$?` must never read a failed task as a success.
pub(crate) fn cmd_submit_result(root: &Path, args: &[String]) -> Result<i32, String> {
    let caller = worker::resolve_caller(root);
    let resolved_agent = caller.effective_worker_name(root);
    let SubmitArgs {
        name,
        ok,
        summary,
        files,
        artifact,
        blocked,
    } = parse_submit_args(args)?;
    let name = match (name, resolved_agent.clone()) {
        (Some(name), _) => name,
        (None, Some(agent)) => agent,
        (None, None) => {
            return Err(
                "mx worker submit-result needs a worker name, or a resolvable worker identity (its tmux pane, or MX_AGENT/MX_WORKER with no controlling tty backed by a record)"
                    .to_string(),
            )
        }
    };
    check_submitter(&caller, resolved_agent.as_deref(), &name)?;
    let target = if ok { "done" } else { "error" };
    let listed: usize = files.iter().chain(&artifact).map(String::len).sum();
    if listed > MAX_PATHS {
        return Err(format!(
            "--files and --artifact name {listed} bytes of paths, more than the {MAX_PATHS} a result line holds; nothing was recorded. Write the list to a file and pass that file with --artifact"
        ));
    }
    // When this caller can take the registry lock, hold it across the append
    // and the status write: a `send` that reopens the worker then sees both or
    // neither. A read-only caller cannot take it, and only queues its status.
    let _lock = registry::lock(root).ok();
    let worker = registry::find(root, &name)?.ok_or_else(|| {
        format!(
            "unknown worker `{}`; {}",
            util::display_safe(&name, false),
            crate::identity::LIST_HINT
        )
    })?;
    // The outbox is in the worker's folder. Appending would create that folder
    // again, where nobody looks.
    if !worker.dir.is_dir() {
        let name = util::display_safe(&name, false);
        return Err(format!(
            "cannot record the result: the outbox of `{name}` is in its folder {}, which was moved or deleted; report the status alone with `mx worker status {name} {target}`",
            util::display_safe(&worker.dir.display().to_string(), false)
        ));
    }
    let summary = summary.unwrap_or_default();
    let blocked = blocked.unwrap_or_default();
    // The line format has no room for a newline: a second line would be read
    // as a second report. Multi-line summaries (--stdin) are folded to spaces.
    let line = inbox::result_line(&inbox::ResultLine {
        ok,
        status: target,
        summary: &report_field(&summary, "--summary"),
        files: &files,
        blocked: &report_field(&blocked, "--blocked"),
        artifact: &artifact,
        stamp: Some(&Stamp::of(root, &worker)),
    });
    let path = if already_reported(&worker, &line) {
        inbox::outbox_path(&worker)
    } else {
        inbox::append_line(&worker, &line)?
    };
    let agent = worker::set_status(root, &name, target).map_err(|e| {
        format!(
            "{e}\nthe result is recorded in {}, but the status of `{}` did not change",
            util::display_safe(&path.display().to_string(), false),
            util::display_safe(&name, false)
        )
    })?;
    print_recorded(root, &name, target, &agent, &path);
    // CLI-04: a recorded failure is a non-zero exit (see the fn doc), so
    // the caller can branch on `$?` without parsing the line just printed.
    Ok(i32::from(!ok))
}

/// Affirm the status only once the persisted record carries it. In
/// the channel fallback the line is already durable and the report
/// queued for the host merge, but that merge may still refuse it:
/// say "queued" instead of printing the target as settled fact.
fn print_recorded(root: &Path, name: &str, target: &str, agent: &Worker, path: &Path) {
    match registry::find(root, name) {
        Ok(Some(record)) if &*record.status == target => {
            println!(
                "{} {} {}",
                util::display_safe(&record.name, false),
                util::display_safe(&record.status, false),
                util::display_safe(&path.display().to_string(), false)
            );
        }
        Ok(Some(record)) => {
            println!(
                "{} {} queued in {} (record still {})",
                util::display_safe(&agent.name, false),
                util::display_safe(&agent.status, false),
                util::display_safe(&path.display().to_string(), false),
                util::display_safe(&record.status, false)
            );
        }
        _ => {
            println!(
                "{} {} queued in {} (record not yet updated)",
                util::display_safe(&agent.name, false),
                util::display_safe(&agent.status, false),
                util::display_safe(&path.display().to_string(), false)
            );
        }
    }
}

/// Whether the last line of the outbox is this very report, written after the
/// last change of the record: its status is still queued or could not be
/// written, and the worker is retrying the whole command.
fn already_reported(worker: &Worker, line: &str) -> bool {
    use std::io::{Read as _, Seek as _, SeekFrom};
    let last = || -> std::io::Result<String> {
        let (mut file, meta) = util::open_regular(&inbox::outbox_path(worker))?;
        // One byte more than the line can take: the newline before it.
        let window = line.len() as u64 + 32;
        file.seek(SeekFrom::Start(meta.len().saturating_sub(window)))?;
        let mut tail = Vec::new();
        file.take(window).read_to_end(&mut tail)?;
        let tail = String::from_utf8_lossy(&tail).into_owned();
        Ok(tail.lines().next_back().unwrap_or_default().to_string())
    };
    let (Ok(last), Some((start, _, end))) = (last(), split_at_stamp(line)) else {
        return false;
    };
    split_at_stamp(&last).is_some_and(|(s, at, e)| (s, e) == (start, end) && at > worker.updated)
}

/// Split a result line around its `at` stamp, the part a retry changes. The
/// last match is the real one: before it only quoted text could look like it,
/// and there the quotes are escaped.
fn split_at_stamp(line: &str) -> Option<(&str, u64, &str)> {
    let (start, rest) = line.rsplit_once(",\"at\":")?;
    let digits = rest.find(|c: char| !c.is_ascii_digit())?;
    Some((start, rest[..digits].parse().ok()?, &rest[digits..]))
}

/// Anything that has to fit on one JSONL line cannot carry a line break.
fn fold_lines(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}
