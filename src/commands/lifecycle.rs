//! The worker lifecycle commands that move, wait on, or remove workers:
//! `restore`, `open`, `send`, `back`, `wait`, `restart`, `kill` and `prune`,
//! plus the shared `find_agent` / `enter_agent` / `enter_session` helpers.

use super::caller::caller_name;
use super::named_in;
use crate::config::Config;
use crate::log;
use crate::registry::{self, Worker};
use crate::tmux::Tmux;
use crate::util;
use crate::worker::{self, RestoreOutcome};
use std::collections::HashSet;
use std::env;
use std::path::Path;
pub(crate) fn cmd_restore(root: &Path, cfg: &Config) -> Result<i32, String> {
    let restored = worker::restore(root, cfg)?;
    if restored.is_empty() {
        println!("No worker to restore; every live session is still running.");
        return Ok(0);
    }
    let mut failed = 0;
    for item in restored {
        match item.outcome {
            RestoreOutcome::Done(desc) => println!("restored  {}", util::display_safe(&desc, false)),
            RestoreOutcome::Starting => println!(
                "starting  {}: still starting; run mx restore again in a minute if it does not come up",
                util::display_safe(&item.name, false)
            ),
            RestoreOutcome::Failed(e) => {
                println!(
                    "failed    {}: {}",
                    util::display_safe(&item.name, false),
                    util::display_safe(&e, false)
                );
                failed += 1;
            }
        }
    }
    if failed > 0 {
        return Err(format!("{failed} worker(s) could not be restored"));
    }
    Ok(0)
}
pub(crate) fn cmd_open(root: &Path, tmux: &Tmux, args: &[String]) -> Result<i32, String> {
    let mut name: Option<&str> = None;
    let mut json = false;
    let mut print = false;
    for arg in args {
        match arg.as_str() {
            "--json" => json = true,
            // An agent has no terminal to attach: `open` failed with tmux's
            // own error and printed nothing usable. The record already carries
            // the session and the socket, so the scriptable form answers with
            // them instead of attaching.
            "--print" => print = true,
            other if other.starts_with('-') && other.len() > 1 => {
                return Err(format!(
                    "unknown option `{}`\n\n  usage: mx worker open NAME [--print|--json]",
                    util::display_safe(other, false)
                ))
            }
            other => {
                if name.is_some() {
                    return Err("mx open takes a single worker name".to_string());
                }
                name = Some(other);
            }
        }
    }
    let name = name.ok_or("mx open needs a worker name")?;
    let agent = find_agent(root, name)?;
    if json || print {
        if json {
            println!(
                "{{\"name\":{},\"session\":{},\"socket\":{}}}",
                registry::json_string(&agent.name),
                registry::json_string(&agent.session),
                registry::json_string(&agent.socket)
            );
        } else {
            println!("{}", util::display_safe(&agent.session, false));
            if !agent.socket.is_empty() {
                println!("{}", util::display_safe(&agent.socket, false));
            }
        }
        return Ok(0);
    }
    let cfg = Config::load(root)?;
    enter_agent(&agent, &cfg, tmux)
}

pub(crate) fn cmd_send(root: &Path, args: &[String]) -> Result<i32, String> {
    // `send` parses no options, so a leading `--flag` is a user asking for one
    // that does not exist: reading it as the worker name answered "needs a
    // message" or "unknown worker" instead of naming the flag. `--` is the
    // documented way to say the next word is the name.
    let args = match args.first().map(String::as_str) {
        Some("--") => &args[1..],
        Some(first) if first.starts_with('-') && first.len() > 1 => {
            return Err(format!(
                "`{first}` is an option, not a worker name (mx worker send NAME TEXT)"
            ));
        }
        _ => args,
    };
    let name = args.first().ok_or("mx send needs a worker name")?;
    let text = args[1..].join(" ");
    if text.trim().is_empty() {
        return Err("mx send needs a message".to_string());
    }
    // Accept a session name too, then send through the locked helper so a
    // concurrent kill cannot be resurrected by the status write.
    let agent = find_agent(root, name)?;
    // Name the sender when the CLI runs inside a worker: the message log is
    // how a parent tells several children apart, and an empty `from` made
    // every child look like the same anonymous caller.
    let from = caller_name(root).unwrap_or_default();
    worker::send_as(root, &agent.name, &from, &text)?;
    Ok(0)
}
pub(crate) fn cmd_back(cfg: &Config, tmux: &Tmux, args: &[String]) -> Result<i32, String> {
    // Strict: one optional session only. A second token used to be
    // ignored, so `mx back a b` silently attached to `a`.
    if let Some(extra) = args.get(1) {
        return Err(format!(
            "unexpected argument `{}`\n\n  usage: mx back [SESSION]",
            util::display_safe(extra, false)
        ));
    }
    let target = args.first().cloned().unwrap_or_else(|| {
        if cfg.general.orchestrator_session.trim().is_empty() {
            env::var("MX_ORCHESTRATOR").unwrap_or_default()
        } else {
            cfg.general.orchestrator_session.trim().to_string()
        }
    });
    if target.trim().is_empty() {
        return Err(
            "no orchestrator session known; pass one explicitly: mx back SESSION".to_string(),
        );
    }
    // The orchestrator is the user's own session, usually on the user's own
    // server: the project's first, then the one this terminal is on, then the
    // default one (a worker's pane is on neither).
    let server = std::iter::once(tmux.clone())
        .chain(Tmux::of_client())
        .chain([Tmux::new("default")])
        .find(|server| server.has_session(&target))
        .ok_or_else(|| {
            format!(
                "orchestrator session `{}` is not running; name another with `mx back SESSION`, or set `orchestrator_session` under [general] (`mx config` prints the file)",
                util::display_safe(&target, false)
            )
        })?;
    enter_session(&target, &server)?;
    Ok(0)
}

pub(crate) fn cmd_wait(root: &Path, args: &[String]) -> Result<i32, String> {
    let mut timeout = 45u64;
    let mut names = Vec::new();
    let mut objective = String::new();
    let mut parent = None;
    let mut idle_settle = None;
    let mut pending_only = false;
    // The structured verdict `worker::wait` already carries, for a script:
    // the text report is the human contract, and a caller that wants to branch
    // on "timed out" or "disappeared" had to parse it.
    let mut json = false;
    let mut listed: Option<Vec<crate::registry::Worker>> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--timeout" | "-t" => {
                timeout = args
                    .get(i + 1)
                    .and_then(|v| v.parse().ok())
                    .ok_or("--timeout needs seconds")?;
                i += 2;
            }
            "--objective" | "-O" => {
                objective.clone_from(
                    args.get(i + 1)
                        .ok_or("--objective needs a name; see `mx objective list`")?,
                );
                i += 2;
            }
            "--parent" => {
                let value = args
                    .get(i + 1)
                    .ok_or("--parent needs a worker name, or an empty string for the roots")?
                    .clone();
                parent = Some(value);
                i += 2;
            }
            "--idle" => {
                idle_settle = Some(true);
                i += 1;
            }
            "--no-idle" => {
                idle_settle = Some(false);
                i += 1;
            }
            "--pending" => {
                pending_only = true;
                i += 1;
            }
            "--json" => {
                json = true;
                i += 1;
            }
            other if other.starts_with('-') && !named_in(&mut listed, root, &args[i]) => {
                return Err(format!(
                    "unknown wait option `{}`\n\n  usage: mx worker wait [NAME...] [--objective NAME] [--parent NAME]\n     [--pending] [--idle|--no-idle] [--json] [--timeout SEC]",
                    util::display_safe(other, false)
                ));
            }
            other => {
                names.push(other.to_string());
                i += 1;
            }
        }
    }
    let names = if names.is_empty() { None } else { Some(names) };
    // A scoped wait - by name, objective or parent - defaults to the strict
    // rule: only a reported status ends it. An explicit list of names is a
    // scope too: a quiet model that is merely thinking must not be reported
    // as finished while its status is still running.
    let scoped = names.is_some() || !objective.trim().is_empty() || parent.is_some();
    let idle_settle = idle_settle.unwrap_or(!scoped);
    let outcome = worker::wait(
        root,
        &worker::WaitRequest {
            names,
            objective,
            parent,
            idle_settle,
            pending_only,
            timeout_secs: timeout,
        },
    )?;
    // The report names workers and their statuses, both read from records.
    if json {
        // Only what the outcome actually carries: the counts live in the
        // report string, and re-deriving them here would be a second parser of
        // the same text. A consumer that wants per-worker statuses reads
        // `mx worker list --json`.
        let disappeared: Vec<String> = outcome
            .disappeared
            .iter()
            .map(|name| registry::json_string(name))
            .collect();
        println!(
            "{{\"report\":{},\"timed_out\":{},\"disappeared\":[{}]}}",
            registry::json_string(&outcome.report),
            outcome.timed_out,
            disappeared.join(",")
        );
    } else {
        println!("{}", util::display_safe(&outcome.report, false));
    }
    // CLI-04 exit codes for `wait`, read off the structured outcome
    // `worker::wait` produces: 0 when the wait completed -- a selected
    // worker finished (`paused`, `denied` and `exited` count), or the wait
    // ended early under the caller's own completion rule (an `--idle` settle, or
    // a wedged pane reported under `errors:`). 1 when the deadline was reached with work
    // still unfinished (`outcome.timed_out`: live pending workers and
    // `pending_approval` workers alike, never an idle-settled one),
    // and 1 when a watched worker disappeared mid-wait
    // (`outcome.disappeared` non-empty: killed with `--forget`, or
    // respawned under the same name), which the report names under
    // `disappeared:`. Errors from `wait` itself (unknown name, empty
    // scope, tmux unavailable) exit 1 via `main`'s `Err` arm. Sibling
    // exits this aligns with, for the one code-side table:
    // `broadcast` exits 1 when nothing was delivered, `spawn-team`
    // exits 1 on any partial team, `submit-result --fail` exits 1 once
    // the failure is recorded, and `doctor` exits 1 (via `Err`) when it
    // found problems -- in every case a produced report must not read as
    // success when the work it describes did not complete.
    if outcome.timed_out || !outcome.disappeared.is_empty() {
        return Ok(1);
    }
    Ok(0)
}

pub(crate) fn cmd_restart(root: &Path, cfg: &Config, args: &[String]) -> Result<i32, String> {
    let mut name = None;
    let mut fresh = false;
    let mut model = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--fresh" => {
                fresh = true;
                i += 1;
            }
            "--model" => {
                model = Some(
                    args.get(i + 1)
                        .ok_or("--model needs a name (an empty value clears it)")?
                        .clone(),
                );
                i += 2;
            }
            other if other.starts_with('-') => {
                return Err(format!(
                    "unknown restart option `{}`\n\nusage: mx worker restart NAME [--fresh] [--model NAME]",
                    util::display_safe(other, false)
                ))
            }
            other => {
                if name.is_some() {
                    return Err("mx worker restart takes one worker name".to_string());
                }
                name = Some(other.to_string());
                i += 1;
            }
        }
    }
    let name = name.ok_or("mx worker restart needs a worker name")?;
    let options = worker::RestartOptions { fresh, model };
    let agent = worker::restart_with(root, cfg, &name, options)?;
    println!(
        "{} restarted in {}",
        util::display_safe(&agent.name, false),
        util::display_safe(&agent.session, false)
    );
    Ok(0)
}

pub(crate) fn cmd_kill(root: &Path, tmux: &Tmux, args: &[String]) -> Result<i32, String> {
    // "mx worker rm --purge NAME" and "mx worker kill NAME --purge" both put
    // the flag where the other expects the payload, so scan every position.
    // A worker name may itself start with dashes - the spawn path accepts
    // them - so an option-looking argument is only rejected when no record
    // carries that exact name. Without this, `kill --weird` could never
    // close the worker `spawn --name --weird` had just created.
    // The listing behind `named_in` is taken only when a `--flag` argument
    // actually appears, so `kill NAME` still parses the store once.
    let mut listed: Option<Vec<Worker>> = None;
    if let Some(other) = args.iter().find(|a| {
        a.starts_with("--")
            && *a != "--forget"
            && *a != "--force"
            && !named_in(&mut listed, root, a.as_str())
    }) {
        if other == "--purge" {
            return Err(
                "unknown kill option `--purge`: not implemented yet; kill closes the tmux\n  session and keeps the record (--forget removes the record)".to_string(),
            );
        }
        return Err(format!(
            "unknown kill option `{}`\n\n  usage: mx worker kill NAME [--forget] [--force]",
            util::display_safe(other, false)
        ));
    }
    // The flag may precede the name ("kill --forget NAME"); taking the
    // first argument blindly made `--forget` the worker name, so the command
    // printed success while removing nothing.
    let forget = args.iter().any(|a| a == "--forget");
    // Only for a worker that means to close its own session; see
    // `check_kill_rights` in `worker::kill`.
    let force = args.iter().any(|a| a == "--force");
    // Skip only the flags themselves: a worker name may legally start with
    // a single dash, and rejecting it was a regression. Strict beyond the
    // first name, though: a second positional used to be ignored while the
    // first worker was closed, so `kill a b` silently killed `a` alone.
    // Refuse before any kill, naming the extra as `objective show` does.
    let mut positionals = args
        .iter()
        .filter(|a| a.as_str() != "--forget" && a.as_str() != "--force");
    let name = positionals.next().ok_or("mx kill needs a worker name")?;
    if let Some(extra) = positionals.next() {
        return Err(format!(
            "unexpected argument `{}`\n\n  usage: mx worker kill NAME [--forget] [--force]",
            util::display_safe(extra, false)
        ));
    }
    worker::kill(root, tmux, name, forget, force)?;
    if forget {
        println!("{} removed", util::display_safe(name, false));
    } else {
        println!("{} closed", util::display_safe(name, false));
    }
    Ok(0)
}

struct PruneArgs {
    want_done: bool,
    failed: bool,
    dry_run: bool,
    parent: Option<String>,
}

fn parse_prune_args(args: &[String]) -> Result<PruneArgs, String> {
    let mut done = false;
    let mut failed = false;
    let mut dry_run = false;
    let mut yes = false;
    // `--parent NAME` scopes the prune to one subtree, which is what `kill`
    // already takes with the worker. No `--root` flag: an empty parent is
    // already the roots, and a flag for it would be a second spelling.
    let mut parent: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        i += 1;
        match arg {
            "--done" => done = true,
            "--failed" => failed = true,
            // Accepted for symmetry with `kill --forget`; prune forgets by
            // default, so the flag is a documented no-op.
            "--forget" => {}
            "--dry-run" => dry_run = true,
            "--yes" => yes = true,
            "--parent" => {
                parent = Some(args.get(i).ok_or("--parent needs a worker name")?.clone());
                i += 1;
            }
            other => {
                return Err(format!(
                    "unknown prune option `{}`\n\n  usage: mx worker prune [--done] [--failed] [--forget] [--dry-run] [--yes] [--parent NAME]",
                    util::display_safe(other, false)
                ));
            }
        }
    }
    // A real removal is destructive and bulk by construction, so it
    // requires an explicit --yes. --dry-run alone (with or without --yes)
    // only lists. Refuse here, before any listing is acted on, so a bare
    // prune modifies nothing and exits with an error.
    if !dry_run && !yes {
        return Err(
            "mx worker prune needs --yes to remove workers (or --dry-run to only list them)\n\n  usage: mx worker prune [--done] [--failed] [--forget] [--dry-run] [--yes] [--parent NAME]"
                .to_string(),
        );
    }
    // Default scope is done only; --failed widens it to the error workers.
    let want_done = done || !failed;
    Ok(PruneArgs {
        want_done,
        failed,
        dry_run,
        parent,
    })
}

/// `mx worker prune [--done] [--failed] [--forget] [--dry-run] [--yes]`.
///
/// Bulk-remove finished workers. After a wave the only way to clear a screen
/// full of done sessions was a `kill --forget` loop, one process per worker;
/// prune does the same kill+forget for every selected record in a single pass.
///
/// Scope is the safe default: with no selector, only `done` workers are
/// touched. `--failed` widens the set to the `error` workers (the status the
/// registry stores for a failed run); `--done` makes the default explicit and
/// unions with `--failed` when both are given.
///
/// Forgetting the record is what prune always does - the point is to clear the
/// list, not just close panes. `--forget` is accepted so `prune --done
/// --forget` reads the same as `kill NAME --forget`, but it changes nothing.
/// `--dry-run` lists the set and removes nothing. A real removal requires
/// `--yes`: without `--yes` and without `--dry-run`, prune refuses before
/// listing or removing anything.
///
/// Revalidation (LC-06): the listing that selects the set is only a
/// candidate list. Each removal goes through
/// [`worker::kill_for_prune`], which re-lists the registry under the lock
/// and re-checks status and `--parent` scope at kill time, so a worker
/// restarted out of `done` since the listing is skipped, not pruned. There
/// is no silent cascade: a descendant that is not itself in the selected
/// set -- still living, or outside the `--parent` scope -- is excluded and
/// named in the output (in the dry-run preview too, under its own heading),
/// while a selected descendant is removed by its own step. The final
/// counter is the number of records actually removed. A worker that cannot be
/// removed is reported and the others still go; the command then fails.
///
/// Run by a worker, prune only sees the workers below it.
pub(crate) fn cmd_prune(root: &Path, args: &[String]) -> Result<i32, String> {
    let PruneArgs {
        want_done,
        failed,
        dry_run,
        parent,
    } = parse_prune_args(args)?;
    let caller = worker::caller_identity(root);
    if let Some(caller) = &caller {
        log::warning(
            "prune",
            &format!(
                "run by worker `{}`: only its own descendants are considered",
                util::display_safe(caller, false)
            ),
        );
    }
    // The candidate listing. It decides who prune *attempts*; each attempt
    // revalidates under the lock (see `kill_for_prune`), so a stale entry
    // here can only cost a skipped line, never a wrongful removal.
    let all = registry::list(root)?;
    let eligible = |w: &Worker| {
        parent.as_ref().is_none_or(|p| worker::is_child(&all, w, p))
            && ((want_done && &*w.status == "done") || (failed && &*w.status == "error"))
            && caller
                .as_ref()
                .is_none_or(|c| worker::is_descendant(&all, c, &w.name))
    };
    let selected: Vec<String> = all
        .iter()
        .filter(|w| eligible(w))
        .map(|w| w.name.to_string())
        .collect();
    if selected.is_empty() {
        println!("no matching workers to prune");
        return Ok(0);
    }
    if dry_run {
        print_prune_preview(&all, &selected);
        return Ok(0);
    }
    let mut removed = 0;
    let mut failures = 0;
    let mut skipped_seen: HashSet<String> = HashSet::new();
    let mut skipped_report: Vec<(String, String)> = Vec::new();
    let selected_names: HashSet<String> = selected.iter().cloned().collect();
    // The listing puts parents first. Children go first here: with its parent's
    // record gone, a worker is no longer below the calling worker.
    for name in selected.iter().rev() {
        let outcome = match worker::kill_for_prune(
            root,
            caller.as_deref(),
            name,
            want_done,
            failed,
            parent.as_deref(),
            &selected_names,
        ) {
            Ok(outcome) => outcome,
            Err(e) => {
                println!(
                    "failed {}: {}",
                    util::display_safe(name, false),
                    util::display_safe(&e, false)
                );
                failures += 1;
                continue;
            }
        };
        for (dname, dstatus) in outcome.excluded_descendants {
            if skipped_seen.insert(dname.clone()) {
                skipped_report.push((dname, dstatus));
            }
        }
        if outcome.removed {
            removed += 1;
            println!("{} pruned", util::display_safe(name, false));
        } else if let Some(reason) = outcome.skip_reason {
            println!(
                "skipped {}: {}",
                util::display_safe(name, false),
                util::display_safe(&reason, false)
            );
        }
    }
    for (name, status) in &skipped_report {
        println!(
            "skipped descendant {} ({}) -- not pruned",
            util::display_safe(name, false),
            util::display_safe(status, false)
        );
    }
    println!("pruned {removed} worker(s)");
    if failures > 0 {
        return Err(format!("{failures} worker(s) could not be pruned"));
    }
    Ok(0)
}

/// What `--dry-run` prints: the workers that would go, and those that stay.
fn print_prune_preview(all: &[Worker], selected: &[String]) {
    let selected_set: HashSet<&str> = selected.iter().map(String::as_str).collect();
    let (left, pruned): (Vec<_>, Vec<_>) = all
        .iter()
        .filter(|w| selected_set.contains(&*w.name))
        .map(|w| (w, worker::prune_refusal(w)))
        .partition(|(_, why)| why.is_some());
    println!("would prune {} worker(s):", pruned.len());
    for (worker, _) in &pruned {
        println!("  {}", util::display_safe(&worker.name, false));
    }
    for (worker, why) in &left {
        println!(
            "would skip {}: {}",
            util::display_safe(&worker.name, false),
            util::display_safe(why.as_deref().unwrap_or_default(), false)
        );
    }
    // Descendants a cascade would have taken but this prune will not: every
    // descendant of a selected worker that is not itself selected. The real run
    // recomputes them per worker at kill time and reports the same shape.
    let mut seen: HashSet<String> = HashSet::new();
    let mut skipped = Vec::new();
    for name in selected {
        for descendant in worker::descendants_from(all, name) {
            if !selected_set.contains(&*descendant.name) && seen.insert(descendant.name.to_string())
            {
                skipped.push((descendant.name.to_string(), descendant.status.to_string()));
            }
        }
    }
    if !skipped.is_empty() {
        println!(
            "would skip {} descendant(s) not in the prune set:",
            skipped.len()
        );
        for (name, status) in &skipped {
            println!(
                "  {} ({})",
                util::display_safe(name, false),
                util::display_safe(status, false)
            );
        }
    }
}

pub(crate) fn find_agent(root: &Path, name: &str) -> Result<Worker, String> {
    // Exact name first: a file read, not a full listing. A miss reuses the one
    // listing `find_with_listing` built to also build the hint, so a failed
    // lookup parses the registry once instead of twice.
    let (found, known) = registry::find_with_listing(root, name)?;
    if let Some(a) = found {
        return Ok(a);
    }
    let known = known.unwrap_or_default();
    if let Some(a) = known.iter().find(|a| &*a.session == name) {
        return Ok(a.clone());
    }
    let hint = if known.is_empty() {
        "no workers exist yet".to_string()
    } else {
        format!(
            "available: {}",
            known
                .iter()
                .map(|a| crate::util::display_safe(&a.name, false))
                .collect::<Vec<_>>()
                .join(", ")
        )
    };
    Err(format!(
        "unknown worker `{}` ({})",
        crate::util::display_safe(name, false),
        hint
    ))
}

pub(crate) fn enter_agent(agent: &Worker, _cfg: &Config, _tmux: &Tmux) -> Result<i32, String> {
    let target = worker::tmux_for(agent);
    if !target.session_live(&agent.session) {
        return Err(format!(
            "session `{}` is gone (start it again with `mx worker restart {}`)",
            util::display_safe(&agent.session, false),
            util::display_safe(&agent.name, false)
        ));
    }
    enter_session(&agent.session, &target)?;
    Ok(0)
}

fn enter_session(session: &str, tmux: &Tmux) -> Result<(), String> {
    if tmux.holds_client() {
        tmux.switch_client(session)?;
    } else {
        tmux.attach(session)?;
    }
    Ok(())
}
