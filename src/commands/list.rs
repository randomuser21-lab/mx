//! `mx worker list` and `mx worker children`: the read-only listings. Both
//! refresh statuses against the config the caller already loaded and stream
//! their JSON array straight to stdout.

use super::write_json_array;
use crate::config::Config;
use crate::dashboard::refresh_statuses;
use crate::log;
use crate::registry;
use crate::util::{self, human_age, shorten_path};
use crate::worker;
use std::io::Write;
use std::path::Path;
pub(crate) fn cmd_list(root: &Path, cfg: &Config, args: &[String]) -> Result<i32, String> {
    let json = args.iter().any(|a| a == "--json");
    let mut objective = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => i += 1,
            "--objective" | "-O" => {
                objective = Some(args.get(i + 1).ok_or("--objective needs a name")?.clone());
                i += 2;
            }
            other => {
                return Err(format!(
                "unknown list option `{}`\n\n  usage: mx worker list [--json] [--objective NAME]",
                util::display_safe(other, false)
            ))
            }
        }
    }
    let mut workers = registry::list(root)?;
    if let Some(name) = objective.as_deref() {
        let slug = crate::objective::slug(name);
        workers.retain(|w| *w.objective == slug);
    }
    // run() already loaded and validated the config; thread it in instead of
    // loading a second time. A hard config error already aborted before we get
    // here, so the listing always has a valid config to refresh against.
    let (warning, _) = refresh_statuses(root, Some(cfg), &mut workers, false);
    if let Some(warning) = warning {
        log::warning("status", &warning);
    }
    if json {
        // Reuse the registry serializer: a hand-written subset silently lost
        // parent/depth/socket and broke worker-to-children messaging. Stream
        // the array straight to stdout instead of building every line first.
        let stdout = std::io::stdout();
        let mut out = std::io::BufWriter::new(stdout.lock());
        write_json_array(&mut out, &workers, |w, worker| {
            write!(w, "{}", registry::to_json_line(worker))
        })
        .map_err(|e| e.to_string())?;
        writeln!(out).map_err(|e| e.to_string())?;
        out.flush().map_err(|e| e.to_string())?;
        return Ok(0);
    }
    if workers.is_empty() {
        println!("No workers yet. Start one with `mx spawn --name auth --task \"...\"`.");
        return Ok(0);
    }
    println!(
        "{:<22} {:<9} {:<20} {:<7} TASK",
        "NAME", "HARNESS", "STATUS", "AGE"
    );
    for a in &workers {
        let task = a.task.lines().next().unwrap_or("");
        // `status_label` already surfaces an idle worker as `waiting`; the
        // `(idle)` suffix tells a human the wait is derived, not reported.
        let status = if a.idle && &*a.status == "running" {
            format!("{} (idle)", a.status_label())
        } else {
            a.status_label().to_string()
        };
        println!(
            "{:<22} {:<9} {:<20} {:<7} {}",
            util::display_safe(&a.name, false),
            util::display_safe(&a.harness, false),
            util::display_safe(&status, false),
            human_age(a.updated),
            shorten_path(&util::display_safe(task, false), 70)
        );
    }
    Ok(0)
}

/// List the workers below a parent: the calling worker by default, or the one
/// named on the command line. The native extensions use this instead of
/// `mx worker list`, so a `message_children`-only policy does not need the
/// broader `list_workers` capability.
///
/// The walk is `worker::subtree`, the same one the MCP `message_children` tool
/// uses, so both surfaces answer identically at every depth.
pub(crate) fn cmd_children(root: &Path, cfg: &Config, args: &[String]) -> Result<i32, String> {
    let mut json = false;
    let mut depth: u64 = 1;
    let mut name: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => {
                json = true;
                i += 1;
            }
            "--depth" | "-D" => {
                let raw = args.get(i + 1).ok_or("--depth needs a number")?;
                depth = raw.parse().map_err(|_| {
                    format!(
                        "invalid depth `{}`\n\n  usage: mx worker children [NAME] [--json] [--depth N]",
                        util::display_safe(raw, false)
                    )
                })?;
                if depth == 0 {
                    return Err("--depth must be at least 1".to_string());
                }
                i += 2;
            }
            other if other.starts_with('-') => {
                return Err(format!(
                    "unknown children option `{}`\n\n  usage: mx worker children [NAME] [--json] [--depth N]",
                    util::display_safe(other, false)
                ))
            }
            other => {
                if name.is_some() {
                    return Err(
                        "mx worker children takes one worker name\n\n  usage: mx worker children [NAME] [--json] [--depth N]"
                            .to_string(),
                    );
                }
                // Naming a parent is what makes the read reachable from a
                // human shell: the default stays the caller, the only parent
                // an mx process can infer.
                name = Some(other.to_string());
                i += 1;
            }
        }
    }
    let parent = match name {
        Some(name) => name,
        None => worker::infer_parent(None),
    };
    if parent.trim().is_empty() {
        return Err(
            "mx worker children needs MX_AGENT or MX_WORKER; run it from inside a worker"
                .to_string(),
        );
    }
    // A parent nobody can name is a typo, not an empty tree: an empty list
    // would read as "this worker has no children". One listing answers both
    // questions: `subtree_from` walks the records this call already parsed
    // instead of re-reading the store, so `children` parses the registry once.
    let all = registry::list(root)?;
    if !all.iter().any(|w| *w.name == parent) {
        return Err(format!(
            "unknown worker `{}`",
            util::display_safe(&parent, false)
        ));
    }
    // CLI-06: a named parent is scoped to the caller's own subtree, like
    // the channel reads (`readable_workers_from`). The caller is the
    // resolved worker when a record backs the claim, or the env-claimed
    // name the channel surfaces use; a caller no record owns (the
    // orchestrator at a human shell) keeps naming any parent, which is
    // what makes the read reachable from outside a worker at all. A pane
    // without a record (`caller_name` = "") is restricted to nothing.
    {
        use std::fmt::Write as _;

        use super::policy::{caller_name, env_agent};
        let claim = caller_name(root).or_else(env_agent);
        let allowed: Option<Vec<String>> = match claim {
            Some(claim) if claim.is_empty() => Some(Vec::new()),
            Some(claim) if all.iter().any(|w| *w.name == claim) => {
                let mut names =
                    worker::subtree_names_from(&all, &claim, all.len() as u64);
                names.push(claim);
                Some(names)
            }
            None | Some(_) => None,
        };
        if let Some(mut allowed) = allowed {
            if !allowed.iter().any(|n| n == &parent) {
                allowed.sort_unstable();
                allowed.dedup();
                let shown: Vec<String> = allowed
                    .iter()
                    .take(8)
                    .map(|n| util::display_safe(n, false))
                    .collect();
                let rest = allowed.len().saturating_sub(8);
                let mut readable = shown.join(", ");
                if rest > 0 {
                    let _ = write!(readable, ", \u{2026}, {rest} more");
                }
                if readable.is_empty() {
                    readable = "nothing".to_string();
                }
                return Err(format!(
                    "worker `{}` is outside your subtree; you may read: {}",
                    util::display_safe(&parent, false),
                    readable
                ));
            }
        }
    }
    let mut children = worker::subtree_from(&all, &parent, depth);
    // The same config `list` refreshes against: a Prime child's real state
    // lives in the daemon roster, so passing `None` here left `mx worker
    // children` showing a stale status the other surfaces already corrected.
    let (warning, _) = refresh_statuses(root, Some(cfg), &mut children, false);
    if let Some(warning) = warning {
        log::warning("status", &warning);
    }
    if json {
        let stdout = std::io::stdout();
        let mut out = std::io::BufWriter::new(stdout.lock());
        write_json_array(&mut out, &children, |w, child| {
            write!(w, "{}", registry::to_json_line(child))
        })
        .map_err(|e| e.to_string())?;
        writeln!(out).map_err(|e| e.to_string())?;
        out.flush().map_err(|e| e.to_string())?;
        return Ok(0);
    }
    if children.is_empty() {
        println!("No children.");
        return Ok(0);
    }
    for a in &children {
        println!(
            "{:<22} {:<9} {}",
            util::display_safe(&a.name, false),
            util::display_safe(a.status_label(), false),
            util::display_safe(&a.session, false)
        );
    }
    Ok(0)
}
