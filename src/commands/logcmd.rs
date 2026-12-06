//! `mx log` and `mx history`: read a log file, `--lines`/`-n` tail length,
//! `--json` as `{"path","lines":[...]}`, `--path` prints just the location.
//! Both commands differ only in which path they resolve; this is the body.

use super::write_json_array;
use crate::log;
use crate::registry;
use crate::util::{self, project_state_dir};
use std::io::Write;
use std::path::{Path, PathBuf};
/// `mx log` — the per-project diagnostic trail (`.mx/mx.log`).
pub(crate) fn cmd_log(root: &Path, args: &[String]) -> Result<i32, String> {
    let Some(path) = log::candidate(root) else {
        return Err(format!(
            "no log: {} does not exist (run mx init)",
            util::display_safe(&project_state_dir(root).display().to_string(), false)
        ));
    };
    dump_log(path, args)
}

/// Print a log file (`mx log` or `mx history`): `--lines`/`-n` tail length,
/// `--json` as `{"path","lines":[...]}`, `--path` prints just the location.
/// Both commands differ only in which path they resolve; this is the body.
fn dump_log(path: PathBuf, args: &[String]) -> Result<i32, String> {
    let mut lines = 40usize;
    if let Some(pos) = args.iter().position(|a| a == "--lines" || a == "-n") {
        lines = args
            .get(pos + 1)
            .and_then(|v| v.parse().ok())
            .ok_or("--lines needs a number")?;
    }
    for a in args {
        match a.as_str() {
            "--json" | "--path" | "--lines" | "-n" => {}
            s if s.starts_with('-') => {
                return Err(format!("unknown option `{}`", util::display_safe(s, false)))
            }
            _ => {}
        }
    }
    let json = args.iter().any(|a| a == "--json");
    let only_path = args.iter().any(|a| a == "--path");
    if only_path {
        println!("{}", util::display_safe(&path.display().to_string(), false));
        return Ok(0);
    }
    // A project that never hit a problem has no file yet; that is not an
    // error, it is the answer.
    let entries = log::read_tail(&path, lines).unwrap_or_default();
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
    dump_log(log::history_path(), args)
}
