//! `mx log` and `mx history`: read a log file, `--lines`/`-n` tail length,
//! `--json` as `{"path","lines":[...]}`, `--path` prints just the location.
//! Both commands differ only in which path they resolve; this is the body.

use super::{write_json_array, ArgCursor};
use crate::log;
use crate::registry;
use crate::util::{self, project_state_dir};
use std::io::Write;
use std::path::Path;
/// `mx log` — the per-project diagnostic trail (`.mx/mx.log`).
pub(crate) fn cmd_log(root: &Path, args: &[String]) -> Result<i32, String> {
    // Validate the tail before the missing-log answer, so a malformed
    // invocation (`mx log extra`, `--json --path`) is a usage error even
    // in a project that was never initialised.
    let (_, _, only_path) = parse_dump_args(args, "mx log")?;
    let Some(path) = log::candidate(root) else {
        // `--path` is the one form that needs no file, so it must answer
        // before the existence check: it used to be the only form that failed,
        // and it failed with a message naming the *directory* as "no log".
        // `mx history --path` has always printed a path that does not exist
        // yet, and the two pages state the same contract.
        if only_path {
            let path = util::project_state_dir(root).join("mx.log");
            println!("{}", util::display_safe(&path.display().to_string(), false));
            return Ok(0);
        }
        return Err(format!(
            "no log yet: {} was never created (mx init creates the state directory)",
            util::display_safe(&project_state_dir(root).display().to_string(), false)
        ));
    };
    dump_log(&path, args, "mx log")
}

/// The strict `mx log`/`mx history` tail: `(lines, json, only_path)`.
/// Positionals and unknown options are refused, and `--json` with
/// `--path` is an explicit conflict rather than `--path` winning silently.
fn parse_dump_args(args: &[String], label: &str) -> Result<(usize, bool, bool), String> {
    let mut lines = 40usize;
    let mut json = false;
    let mut only_path = false;
    // Kept custom, not `unknown_option`: this refusal has no command word
    // (`unknown option`, not `unknown log option`), and a bare `-` is an
    // unexpected argument rather than an option.
    let mut cursor = ArgCursor::new(args);
    while let Some(arg) = cursor.next() {
        match arg {
            "--json" => json = true,
            "--path" => only_path = true,
            "--lines" | "-n" => {
                let raw = cursor.flag_value("--lines needs a number")?;
                lines = raw.parse().map_err(|_| "--lines needs a number".to_string())?;
            }
            s if ArgCursor::looks_like_option(s) && s.len() > 1 => {
                return Err(format!(
                    "unknown option `{}`\n\n  usage: {label} [--lines N] [--json] [--path]",
                    util::display_safe(s, false)
                ))
            }
            other => {
                return Err(format!(
                    "unexpected argument `{}`\n\n  usage: {label} [--lines N] [--json] [--path]",
                    util::display_safe(other, false)
                ))
            }
        }
    }
    if json && only_path {
        return Err(format!(
            "{label} --json and --path are exclusive: --path prints only the location, --json prints the lines; pass one"
        ));
    }
    Ok((lines, json, only_path))
}

/// Print a log file (`mx log` or `mx history`): `--lines`/`-n` tail length,
/// `--json` as `{"path","lines":[...]}`, `--path` prints just the location.
/// Both commands differ only in which path they resolve; this is the body.
fn dump_log(path: &Path, args: &[String], label: &str) -> Result<i32, String> {
    let (lines, json, only_path) = parse_dump_args(args, label)?;
    if only_path {
        println!("{}", util::display_safe(&path.display().to_string(), false));
        return Ok(0);
    }
    // A project that never hit a problem has no file yet; that is not an
    // error, it is the answer. Every other read failure is not: swallowing it
    // printed `(empty)` at exit 0 for a log mx could not open (EACCES, EISDIR),
    // which reads as "nothing to see" about a file nobody looked at.
    let entries = match log::read_tail(path, lines) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => {
            return Err(format!(
                "cannot read {}: {}",
                util::display_safe(&path.display().to_string(), false),
                util::display_safe(&e.to_string(), false)
            ))
        }
    };
    if json {
        let stdout = std::io::stdout();
        let mut out = std::io::BufWriter::new(stdout.lock());
        write!(
            out,
            "{{\"path\":{},\"lines\":",
            registry::json_string(&path.display().to_string())
        )
        .map_err(|e| e.to_string())?;
        write_json_array(&mut out, &entries, |w, line| {
            write!(w, "{}", registry::json_string(line))
        })
        .map_err(|e| e.to_string())?;
        writeln!(out, "}}").map_err(|e| e.to_string())?;
        out.flush().map_err(|e| e.to_string())?;
        return Ok(0);
    }
    if entries.is_empty() {
        println!(
            "{}  (empty)",
            util::display_safe(&path.display().to_string(), false)
        );
        return Ok(0);
    }
    for line in &entries {
        println!("{}", util::display_safe(line, false));
    }
    Ok(0)
}

/// `mx history` — the global audit trail of every mx invocation and error.
///
/// Reads `state_home()/history.log`, the cross-project counterpart to the
/// per-project `mx log`. Works with no project state and a broken config, so it
/// sits next to `log` in the early dispatch.
pub(crate) fn cmd_history(args: &[String]) -> Result<i32, String> {
    dump_log(&log::history_path(), args, "mx history")
}
