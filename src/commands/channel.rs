//! `mx worker inbox`, `messages` and `broadcast`: the JSONL channels a worker
//! writes and reads. A channel read is bounded by the caller's subtree, and the
//! inbox and messages surfaces share one body apart from their labels.

use super::caller::{caller_name, env_agent};
use super::ArgCursor;
use crate::inbox;
use crate::log;
use crate::messages;
use crate::registry::{self, Worker};
use crate::util;
use crate::worker;
use std::collections::HashSet;
use std::io::Write;
use std::path::Path;
/// The worker this CLI process belongs to, for scoping a channel read.
///
/// `worker::caller_identity` is authoritative but deliberately drops the
/// environment when the process owns a terminal: a human shell must never be
/// read as the worker whose name happens to be exported there. That is right
/// for a person and wrong for a test harness driving the real binary, so
/// `MX_AGENT/MX_WORKER` decides when the pane did not. A stale name no record
/// owns is dropped by `readable_workers_from`, which leaves that caller
/// unrestricted.
fn inbox_caller(root: &Path) -> Option<String> {
    caller_name(root).or_else(env_agent)
}

/// The workers whose channel `caller` may read: itself and its whole
/// subtree, over a registry listing the caller already parsed.
///
/// `mx worker inbox --all` needs the records twice: once to decide what the
/// caller may read and once to drain each channel. Handing the snapshot in
/// keeps that to the single parse the command makes, instead of the three a
/// `--all` invocation used to make (the scope walk, `subtree`, then the
/// drain loop). `None` means unrestricted: the orchestrator and a caller no
/// record owns keep reading everything.
pub(crate) fn readable_workers_from(all: &[Worker], caller: &str) -> Option<HashSet<String>> {
    let caller = caller.trim();
    if caller.is_empty() || !all.iter().any(|w| &*w.name == caller) {
        return None;
    }
    // The snapshot is the caller's, so the walk below never re-lists the
    // registry: it must not sit inside the per-worker loop of `--all` either.
    let mut allowed: HashSet<String> = worker::subtree_names_from(all, caller, all.len() as u64)
        .into_iter()
        .collect();
    allowed.insert(caller.to_string());
    Some(allowed)
}

/// The refusal for a channel read outside the caller's subtree. It names the
/// worker that was asked for and what the caller may actually read, because a
/// bare "denied" leaves a parent guessing which of its names are in range.
pub(crate) fn outside_channel_scope(name: &str, allowed: &HashSet<String>) -> String {
    const SHOWN: usize = 8;
    let mut names: Vec<&str> = allowed.iter().map(String::as_str).collect();
    names.sort_unstable();
    let mut list: Vec<String> = names
        .iter()
        .take(SHOWN)
        .map(|n| util::display_safe(n, false))
        .collect();
    let rest = names.len().saturating_sub(SHOWN);
    if rest > 0 {
        list.push(format!("…, {rest} more"));
    }
    // The caller is always in its own set, so the list is never empty; the
    // fallback keeps the sentence readable if that ever stops being true.
    let readable = if list.is_empty() {
        "nothing".to_string()
    } else {
        list.join(", ")
    };
    format!(
        "worker `{}` is outside your subtree; you may read: {}",
        util::display_safe(name, false),
        readable
    )
}
/// Which channel a [`cmd_channel`] read drains. The inbox and messages
/// surfaces are byte-for-byte identical apart from the labels in their
/// diagnostics and the reader they call, so the difference is captured here.
#[derive(Clone, Copy)]
enum Channel {
    Inbox,
    Messages,
}

impl Channel {
    /// Word used in usage lines and diagnostics: "inbox" or "messages".
    fn label(self) -> &'static str {
        match self {
            Channel::Inbox => "inbox",
            Channel::Messages => "messages",
        }
    }

    /// Whether this worker has anything to read at all.
    fn has(self, root: &Path, worker: &Worker) -> bool {
        match self {
            Channel::Inbox => inbox::has_outbox(worker),
            Channel::Messages => messages::has_log(root, &worker.name),
        }
    }

    /// Scan the channel since `reader`'s cursor without saving it. The
    /// caller delivers the pending outcome (prints and flushes it) and only
    /// then commits, so a crash before the commit replays the lines for
    /// that reader instead of losing them (at-least-once).
    fn read_pending(
        self,
        root: &Path,
        worker: &Worker,
        options: &inbox::Options,
        reader: &inbox::ReaderKey,
    ) -> Result<inbox::PendingRead, String> {
        match self {
            Channel::Inbox => inbox::read_pending_for_reader(root, worker, options, reader),
            Channel::Messages => messages::read_pending_for_reader(root, worker, options, reader),
        }
    }
}

struct ChannelArgs {
    name: Option<String>,
    all: bool,
    json: bool,
    since: Option<inbox::Cursor>,
    reset: bool,
}

fn parse_channel_args(label: &str, args: &[String]) -> Result<ChannelArgs, String> {
    let mut name: Option<String> = None;
    let mut all = false;
    let mut json = false;
    let mut since: Option<inbox::Cursor> = None;
    let mut reset = false;
    let mut cursor = ArgCursor::new(args);
    while let Some(arg) = cursor.next() {
        match arg {
            "--all" => {
                all = true;
            }
            "--json" => {
                json = true;
            }
            "--reset" => {
                reset = true;
            }
            "--since" => {
                let value = cursor.flag_value("--since needs a cursor")?;
                since = Some(inbox::Cursor::decode(value)?);
            }
            other if ArgCursor::looks_like_option(other) => {
                // `unknown_option` indents its hint by two spaces; this
                // refusal has always printed its usage flush-left, so it
                // keeps its exact format string.
                return Err(format!(
                    "unknown {} option `{}`\n\nusage: mx worker {} [NAME] [--all] [--json] [--since CURSOR] [--reset]",
                    label,
                    util::display_safe(other, false),
                    label
                ));
            }
            other => {
                if name.is_some() {
                    return Err(format!("mx worker {label} takes one worker name"));
                }
                name = Some(other.to_string());
            }
        }
    }
    Ok(ChannelArgs {
        name,
        all,
        json,
        since,
        reset,
    })
}

/// Shared body of `mx worker inbox` and `mx worker messages`: read a JSONL
/// channel a worker writes, advancing the reading caller's own persisted
/// cursor. Delivery is at-least-once, never exactly-once: the reader key is
/// `ReaderKey::resolved` over the already-resolved `inbox_caller`, so two
/// parents reading the same worker advance independently, and a pending
/// read is committed only after its lines have been printed and flushed --
/// a crash between delivery and commit replays those lines on the next
/// read by the same reader. Pull-only and read-only: the channel itself
/// is never modified. `channel` selects the outbox or the message log;
/// every label in the output derives from it.
fn cmd_channel(channel: Channel, root: &Path, args: &[String]) -> Result<i32, String> {
    let label = channel.label();
    let ChannelArgs {
        name,
        all,
        json,
        since,
        reset,
    } = parse_channel_args(label, args)?;
    let caller = inbox_caller(root);
    // A worker's pane without a record here has no name, so it has no cursor of
    // its own: moving the default one would hide the lines from the
    // orchestrator, whose cursor that is.
    let nameless = caller.as_deref().is_some_and(str::is_empty);
    if nameless && since.is_none() {
        log::warning(
            label,
            "this pane has no worker record: the read position is not saved",
        );
    }
    let options = inbox::Options {
        since,
        reset,
        // A replay from an explicit cursor must not move the stored position;
        // a plain read and --reset both persist where they stopped.
        persist: since.is_none() && !nameless,
    };
    if since.is_some() && all {
        return Err("--since takes one worker; it cannot be combined with --all".to_string());
    }
    if name.is_some() && all {
        // Silently ignoring the name would read every worker while the caller
        // believes it asked for one.
        return Err(format!("mx worker {label} takes a name or --all, not both"));
    }
    if since.is_some() && reset {
        return Err("--since and --reset both choose a starting point; use one".to_string());
    }
    // Every channel read below is bounded by the caller's subtree: a worker's
    // reports are its own and its descendants', never a sibling's. `None` is
    // the orchestrator, or a caller no record owns, and stays unrestricted.
    // One parse of the registry serves the whole command: the scope below and
    // every worker the `--all` loop drains read this snapshot, so a many-worker
    // project no longer re-parses the store once per worker.
    let workers = registry::list(root)?;
    // The cursor is keyed by this already-resolved caller alone: build the
    // reader key from `inbox_caller` (which prefers the resolved caller
    // name) and never re-read `MX_AGENT`/`MX_WORKER` here as a forgeable
    // fallback when a resolved caller exists. `None` (the orchestrator)
    // resolves to the legacy per-worker cursor, as before.
    let reader = inbox::ReaderKey::resolved(caller.as_deref());
    let scope = readable_workers_from(&workers, caller.as_deref().unwrap_or_default());
    if all {
        return read_all(
            channel,
            root,
            &workers,
            scope.as_ref(),
            &options,
            &reader,
            json,
        );
    }
    let name = match name {
        Some(name) => name,
        // Inside a worker the natural default is its own channel: the CLI is
        // how a worker reads back what it reported, and requiring a name it
        // already carries in MX_AGENT was a papercut.
        None => caller.ok_or_else(|| format!("mx worker {label} needs a worker name or --all"))?,
    };
    // Same snapshot the scope above used: a single-worker read must not
    // re-parse the registry it already holds.
    let worker = workers.iter().find(|w| *w.name == name).ok_or_else(|| {
        format!(
            "unknown worker '{}'; {}",
            util::display_safe(&name, false),
            crate::identity::LIST_HINT
        )
    })?;
    if let Some(allowed) = scope.as_ref() {
        if !allowed.contains(&*worker.name) {
            return Err(outside_channel_scope(&worker.name, allowed));
        }
    }
    read_one(channel, root, worker, &options, &reader, json)
}

/// `--all`: every channel the caller may read, one report.
fn read_all(
    channel: Channel,
    root: &Path,
    workers: &[Worker],
    scope: Option<&HashSet<String>>,
    options: &inbox::Options,
    reader: &inbox::ReaderKey,
    json: bool,
) -> Result<i32, String> {
    let label = channel.label();
    // Drain and print one worker at a time: the whole `--all` report used
    // to be accumulated in memory before a single byte was written, so a
    // project with many workers held every channel at once.
    let stdout = std::io::stdout();
    let mut out = std::io::BufWriter::new(stdout.lock());
    if json {
        write!(out, "{{\"workers\":{{").map_err(|e| e.to_string())?;
    }
    let mut first = true;
    let mut unread = 0;
    for worker in workers {
        // Out of scope first: a worker whose channel this caller may not
        // read is not even stat'ed, let alone drained.
        if scope.is_some_and(|allowed| !allowed.contains(&*worker.name)) {
            continue;
        }
        // Only workers that actually have a channel appear in the dict.
        if !channel.has(root, worker) {
            continue;
        }
        let read = channel.read_pending(root, worker, options, reader);
        if json {
            if !first {
                write!(out, ",").map_err(|e| e.to_string())?;
            }
            first = false;
        }
        // The cursors of the workers before this one are saved already, so
        // stopping here would lose their lines in a report cut short.
        let mut pending = match read {
            Ok(pending) => pending,
            Err(e) => {
                unread += 1;
                let e = util::display_safe(&e, false);
                let name = util::display_safe(&worker.name, false);
                log::error(label, &format!("cannot read `{name}`: {e}"));
                if json {
                    write!(
                        out,
                        "{}:{{\"cursor\":null,\"lines\":[],\"skipped\":0,\"error\":{}}}",
                        registry::json_string(&worker.name),
                        registry::json_string(&e)
                    )
                    .map_err(|e| e.to_string())?;
                }
                continue;
            }
        };
        for warning in &pending.outcome.warnings {
            log::warning(label, warning);
        }
        if json {
            write!(
                out,
                "{}:{{\"cursor\":{},\"lines\":{},\"skipped\":{}}}",
                registry::json_string(&worker.name),
                pending
                    .outcome
                    .cursor
                    .as_ref()
                    .map_or_else(|| "null".to_string(), |c| registry::json_string(c)),
                pending.outcome.lines_json(),
                pending.outcome.skipped
            )
            .map_err(|e| e.to_string())?;
        } else {
            print_inbox_lines(&worker.name, &pending.outcome, &mut out)?;
        }
        // Delivery before acknowledgement, streaming or not: this
        // worker's bytes are flushed out of the buffered writer
        // before its cursor is committed. A failed write or flush
        // propagates above and leaves the pending read uncommitted,
        // so the lines replay for this reader on the next read
        // (at-least-once, never exactly-once).
        out.flush().map_err(|e| e.to_string())?;
        commit_after_delivery(&mut pending, label);
    }
    if json {
        writeln!(out, "}}}}").map_err(|e| e.to_string())?;
    }
    out.flush().map_err(|e| e.to_string())?;
    if unread > 0 {
        return Err(format!(
            "the {label} of {unread} worker(s) could not be read"
        ));
    }
    Ok(0)
}

fn read_one(
    channel: Channel,
    root: &Path,
    worker: &Worker,
    options: &inbox::Options,
    reader: &inbox::ReaderKey,
    json: bool,
) -> Result<i32, String> {
    let label = channel.label();
    let mut pending = channel.read_pending(root, worker, options, reader)?;
    for warning in &pending.outcome.warnings {
        log::warning(label, warning);
    }
    if json {
        println!(
            "{{\"name\":{},\"cursor\":{},\"lines\":{},\"skipped\":{}}}",
            registry::json_string(&worker.name),
            pending
                .outcome
                .cursor
                .as_ref()
                .map_or_else(|| "null".to_string(), |c| registry::json_string(c)),
            pending.outcome.lines_json(),
            pending.outcome.skipped
        );
        std::io::stdout().flush().map_err(|e| e.to_string())?;
    } else if pending.outcome.present {
        // Human output distinguishes "nothing new" (silence) from "this
        // worker never wrote anything", which JSON consumers read from the
        // null cursor instead. `print_inbox_lines` flushes before it
        // returns, so reaching the commit below means delivery happened.
        print_inbox_lines(&worker.name, &pending.outcome, &mut std::io::stdout())?;
    } else {
        let empty = match channel {
            Channel::Inbox => "no OUTBOX.jsonl yet",
            Channel::Messages => "no messages yet",
        };
        println!(
            "{}: {} ({})",
            util::display_safe(&worker.name, false),
            empty,
            util::display_safe(&pending.outcome.path.display().to_string(), false)
        );
        std::io::stdout().flush().map_err(|e| e.to_string())?;
    }
    // Commit only now, after the outcome above was printed and flushed:
    // a crash before this point replays the lines for this reader on the
    // next read (at-least-once, never exactly-once).
    commit_after_delivery(&mut pending, label);
    Ok(0)
}

/// `mx worker inbox`: read the JSONL outbox a worker writes, advancing the
/// reading caller's persisted cursor after the lines are printed and
/// flushed. Delivery is at-least-once, never exactly-once (see
/// `cmd_channel`). Pull-only and read-only: the outbox itself is never
/// modified.
pub(crate) fn cmd_inbox(root: &Path, args: &[String]) -> Result<i32, String> {
    cmd_channel(Channel::Inbox, root, args)
}

/// Acknowledge a pending read whose outcome has just been delivered
/// (printed and flushed by the caller). Only call this after that
/// delivery: committing saves the reader's cursor, so a failure here
/// leaves the lines to replay on the next read by the same reader
/// (at-least-once). Degrades to a `cursor not saved` warning, as the old
/// commit-before-return path did, instead of failing a read the caller
/// already received.
fn commit_after_delivery(pending: &mut inbox::PendingRead, label: &str) {
    if let Err(e) = pending.commit() {
        log::warning(
            label,
            &format!("cursor not saved: {}", util::display_safe(&e, false)),
        );
    }
}

/// Human output: one prefixed line per message. A malformed line still
/// prints, marked as such, so nothing is swallowed silently. Every line
/// and the final flush are checked: an error returns before the caller
/// commits the pending read, so undelivered lines replay next time.
fn print_inbox_lines(
    name: &str,
    outcome: &inbox::Outcome,
    out: &mut impl std::io::Write,
) -> Result<(), String> {
    // `name` is a worker record name and `text` a line of its outbox: both are
    // untrusted display data on a human path.
    let name = crate::util::display_safe(name, false);
    for line in &outcome.lines {
        let text = crate::util::display_safe(&line.text, false);
        match line.json_text() {
            Some(json) => {
                writeln!(out, "{}:{}  {}", name, line.number, json).map_err(|e| e.to_string())?;
            }
            None => {
                writeln!(out, "{}:{}  invalid JSON: {}", name, line.number, text)
                    .map_err(|e| e.to_string())?;
            }
        }
    }
    out.flush().map_err(|e| e.to_string())
}

/// `mx worker messages NAME`: read what callers messaged this worker, as
/// `worker::send_as` appended it to the message log. It shares the inbox's
/// read: a stored cursor advances on a plain read, `--since` replays without
/// consuming, `--reset` starts over.
pub(crate) fn cmd_messages(root: &Path, args: &[String]) -> Result<i32, String> {
    cmd_channel(Channel::Messages, root, args)
}

/// `mx worker broadcast`: one message to every live worker of a scope,
/// excluding the caller and its ancestors.
pub(crate) fn cmd_broadcast(root: &Path, args: &[String]) -> Result<i32, String> {
    let mut objective: Option<String> = None;
    let mut parent: Option<String> = None;
    let mut message: Vec<String> = Vec::new();
    // No `take_rest` free-tail shortcut here: as before, `--objective` /
    // `--parent` are still recognised after the message has started, and
    // only an unrecognised dash token is payload once `message` is
    // non-empty. The guard below preserves exactly that.
    let mut cursor = ArgCursor::new(args);
    while let Some(arg) = cursor.next() {
        match arg {
            "--objective" => {
                let value = cursor.flag_value("--objective needs a name")?.clone();
                if objective.is_some() {
                    return Err("--objective takes one objective".to_string());
                }
                objective = Some(value);
            }
            "--parent" => {
                let value = cursor.flag_value("--parent needs a name")?.clone();
                if parent.is_some() {
                    return Err("--parent takes one name".to_string());
                }
                parent = Some(value);
            }
            other if ArgCursor::looks_like_option(other) && message.is_empty() => {
                // Flush-left usage, as before (see `cmd_channel`).
                return Err(format!(
                    "unknown broadcast option `{}`\n\nusage: mx worker broadcast --objective NAME|--parent NAME MESSAGE",
                    util::display_safe(other, false)
                ));
            }
            other => {
                message.push(other.to_string());
            }
        }
    }
    let text = message.join(" ");
    if text.trim().is_empty() {
        return Err("mx worker broadcast needs a message".to_string());
    }
    let scope = match (objective, parent) {
        (Some(objective), _) => worker::BroadcastScope::Objective(objective),
        (None, Some(parent)) => worker::BroadcastScope::Parent(parent),
        (None, None) => {
            return Err("mx worker broadcast needs --objective NAME or --parent NAME".to_string());
        }
    };
    // The plain CLI knows no caller identity outside a worker; the same
    // broadcast from inside a worker excludes the caller chain.
    let caller = caller_name(root).unwrap_or_default();
    let result = worker::broadcast(root, &caller, &scope, &text)?;
    // Names and failure reasons come from records and tmux, so both go
    // through the display sanitizer like every other record print.
    let delivered = if result.delivered.is_empty() {
        "none".to_string()
    } else {
        util::display_safe(&result.delivered.join(", "), false)
    };
    let failed = if result.failed.is_empty() {
        "none".to_string()
    } else {
        util::display_safe(&result.failed.join("; "), false)
    };
    println!("Delivered to: {delivered}. Failed: {failed}.");
    if result.delivered.is_empty() {
        return Ok(1);
    }
    Ok(0)
}
