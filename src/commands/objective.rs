//! `mx objective list|show|write|rm`: the shared objective document a team of
//! workers answers to, written by the orchestrator and read at spawn time.

use super::{unknown_option, write_json_array, ArgCursor};
use crate::registry;
use crate::util::{self, shorten_path};
use crate::vocabulary::help::OBJECTIVE_HELP;
use std::io::Write;
use std::path::Path;
/// The shared objective document a team of workers answers to. Written by the
/// orchestrator, read at spawn time: `mx worker spawn --objective NAME` records
/// the slug and folds the text into the brief of every worker that carries it.
pub(crate) fn cmd_objective(root: &Path, args: &[String]) -> Result<i32, String> {
    let mut cursor = ArgCursor::new(args);
    let Some(sub) = cursor.next() else {
        print!("{OBJECTIVE_HELP}");
        return Ok(0);
    };
    let rest = cursor.rest();
    match sub {
        "list" | "ls" => {
            // Strict: `list` takes no name, so anything but --json is a
            // mistake to name, not text to swallow.
            let mut json = false;
            let mut cursor = ArgCursor::new(rest);
            while let Some(arg) = cursor.next() {
                match arg {
                    "--json" => json = true,
                    other => {
                        return Err(format!(
                            "unexpected argument `{}`\n\n  usage: mx objective list [--json]",
                            util::display_safe(other, false)
                        ))
                    }
                }
            }
            let workers = registry::list(root)?;
            let entries = crate::objective::list(root);
            // One pass over the workers to count each objective, instead of a
            // full scan per objective document (and another per orphan check).
            let mut counts: std::collections::HashMap<&str, usize> =
                std::collections::HashMap::new();
            for worker in &workers {
                if !worker.objective.is_empty() {
                    *counts.entry(&worker.objective).or_insert(0) += 1;
                }
            }
            let count = |slug: &str| counts.get(slug).copied().unwrap_or(0);
            if json {
                let stdout = std::io::stdout();
                let mut out = std::io::BufWriter::new(stdout.lock());
                write_json_array(&mut out, &entries, |w, (slug, path)| {
                    write!(
                        w,
                        "{{\"objective\":{},\"workers\":{},\"path\":{}}}",
                        registry::json_string(slug),
                        count(slug),
                        registry::json_string(&path.display().to_string())
                    )
                })
                .map_err(|e| e.to_string())?;
                writeln!(out).map_err(|e| e.to_string())?;
                out.flush().map_err(|e| e.to_string())?;
                return Ok(0);
            }
            // A worker may carry an objective whose document was never
            // written, or was removed later. Naming them keeps the count from
            // silently disagreeing with `mx worker list`.
            let mut orphans: Vec<&str> = workers
                .iter()
                .filter(|w| !w.objective.is_empty() && !entries.iter().any(|(s, _)| s == &*w.objective))
                .map(|w| &*w.objective)
                .collect();
            orphans.sort_unstable();
            orphans.dedup();
            if entries.is_empty() && orphans.is_empty() {
                println!(
                    "No objectives yet. Create one with `mx objective write NAME \"goal\"`, then\nspawn a team with `mx worker spawn --objective NAME ...`."
                );
                return Ok(0);
            }
            if !entries.is_empty() {
                println!("{:<28} {:<8} FILE", "OBJECTIVE", "WORKERS");
                for (slug, path) in &entries {
                    println!(
                        "{:<28} {:<8} {}",
                        util::display_safe(slug, false),
                        count(slug),
                        shorten_path(&util::display_safe(&path.display().to_string(), false), 60)
                    );
                }
            }
            if !orphans.is_empty() {
                println!();
                let named: Vec<String> = orphans
                    .iter()
                    .map(|slug| util::display_safe(slug, false))
                    .collect();
                println!("workers with no document: {}", named.join(", "));
            }
            Ok(0)
        }
        "show" | "cat" => {
            let mut cursor = ArgCursor::new(rest);
            let Some(name) = cursor.next() else {
                return Err("mx objective show needs a name; see `mx objective list`".to_string());
            };
            // Strict: one name only. A second token used to be ignored, so
            // `show a b` silently showed `a`. `peek` names the extra before
            // the dash check below, exactly as the indexed form did.
            if let Some(extra) = cursor.peek() {
                return Err(format!(
                    "unexpected argument `{}`\n\n  usage: mx objective show NAME",
                    util::display_safe(extra, false)
                ));
            }
            if ArgCursor::looks_like_option(name) && name.len() > 1 {
                return Err(format!(
                    "unexpected argument `{}`\n\n  usage: mx objective show NAME",
                    util::display_safe(name, false)
                ));
            }
            let slug = crate::objective::slug(name);
            match crate::objective::read_document(root, &slug) {
                Some(text) if !text.is_empty() => {
                    // Only a file mx did not write can pass the limit. Whoever
                    // edits this output and writes it back must know.
                    let path = crate::objective::path(root, &slug);
                    let limit = crate::objective::MAX_OBJECTIVE_BYTES;
                    if std::fs::metadata(&path).is_ok_and(|meta| meta.len() > limit as u64) {
                        crate::log::warning(
                            "objective",
                            &format!(
                                "only the first {limit} bytes of `{slug}` are shown; the whole document is {}",
                                path.display()
                            ),
                        );
                    }
                    // The document is written by the orchestrator but lives in
                    // a file mx does not control: keep its line breaks, drop
                    // any escape or control character.
                    println!("{}", util::display_safe(&text, true));
                    Ok(0)
                }
                Some(_) => {
                    println!("{}: the document is empty", util::display_safe(&slug, false));
                    Ok(0)
                }
                None => Err(format!(
                    "no objective named `{}` ({}); see `mx objective list`",
                    util::display_safe(&slug, false),
                    util::display_safe(&crate::objective::path(root, &slug).display().to_string(), false)
                )),
            }
        }
        "write" | "new" | "set" => {
            let mut stdin = false;
            let mut force = false;
            let mut name = None;
            let mut words = Vec::new();
            let mut options = true;
            let mut cursor = ArgCursor::new(rest);
            while let Some(arg) = cursor.next() {
                match arg {
                    // After `--` every token is NAME or TEXT, so a goal can
                    // quote `--force` or `--stdin`.
                    "--" if options => options = false,
                    other if !options => match name {
                        None => name = Some(other.to_string()),
                        Some(_) => words.push(other.to_string()),
                    },
                    "--stdin" => stdin = true,
                    "--force" | "-f" => force = true,
                    // `--root`/`--socket` written in TEXT are payload, not
                    // globals: the CLI leaves them in a `write` tail, so keep
                    // them as words here instead of refusing them. Mirror the
                    // spellings `parse_global_flag` recognises before a command.
                    other
                        if ArgCursor::looks_like_option(other)
                            && !matches!(other, "--root" | "-C" | "--socket")
                            && !other.starts_with("--root=")
                            && !other.starts_with("--socket=") =>
                    {
                        return Err(unknown_option(
                            "objective",
                            other,
                            "usage: mx objective write NAME [--stdin] [--force] [--] [TEXT...]",
                        ))
                    }
                    other => {
                        if name.is_none() {
                            name = Some(other.to_string());
                        } else {
                            words.push(other.to_string());
                        }
                    }
                }
            }
            let name = name.ok_or("mx objective write needs a name")?;
            let slug = crate::objective::slug(&name);
            let mut text = if stdin {
                let mut buffer = String::new();
                std::io::Read::read_to_string(&mut std::io::stdin(), &mut buffer)
                    .map_err(|e| format!("cannot read stdin: {e}"))?;
                buffer
            } else {
                words.join(" ")
            };
            if text.trim().is_empty() {
                return Err(
                    "the objective text is empty; pass it as an argument or with --stdin".to_string(),
                );
            }
            if !text.ends_with('\n') {
                text.push('\n');
            }
            let existing = crate::objective::path(root, &slug);
            if existing.is_file() && !force {
                return Err(format!(
                    "objective `{}` already exists ({}); pass --force to replace it",
                    util::display_safe(&slug, false),
                    util::display_safe(&existing.display().to_string(), false)
                ));
            }
            let path = crate::objective::write(root, &slug, &text)?;
            let chars = text.trim().chars().count();
            let brief = crate::objective::MAX_BRIEF_CHARS;
            if chars > brief {
                crate::log::warning(
                    "objective",
                    &format!(
                        "`{slug}` is {chars} characters: a worker's brief carries the first {brief} and points at the file for the rest"
                    ),
                );
            }
            println!(
                "{} {}",
                util::display_safe(&slug, false),
                util::display_safe(&path.display().to_string(), false)
            );
            Ok(0)
        }
        "rm" | "remove" | "delete" => {
            let mut cursor = ArgCursor::new(rest);
            let Some(name) = cursor.next() else {
                return Err("mx objective rm needs a name; see `mx objective list`".to_string());
            };
            // Strict (CLI-02): validate the whole tail *before* removing
            // anything, so `objective rm a b` refuses instead of silently
            // deleting `a`. `peek` names the extra before the dash check,
            // exactly as the indexed form did.
            if let Some(extra) = cursor.peek() {
                return Err(format!(
                    "unexpected argument `{}`\n\n  usage: mx objective rm NAME",
                    util::display_safe(extra, false)
                ));
            }
            if ArgCursor::looks_like_option(name) && name.len() > 1 {
                return Err(format!(
                    "unexpected argument `{}`\n\n  usage: mx objective rm NAME",
                    util::display_safe(name, false)
                ));
            }
            let slug = crate::objective::slug(name);
            crate::objective::remove(root, &slug)?;
            println!("removed {}", util::display_safe(&slug, false));
            Ok(0)
        }
        other => Err(format!(
            "unknown objective subcommand `{}`{}\n\n  mx objective list|show|write|rm\n  mx objective --help explains the file",
            util::display_safe(other, false),
            crate::commands::subcommand_suggestion("objective", other)
        )),
    }
}
