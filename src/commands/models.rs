//! `mx models`: a harness's model names, from its `models_command` when
//! configured, else its static `models` list. The parsing helpers turn a
//! harness's table or JSON catalog into a flat list of names.

use crate::config::Config;
use crate::registry;
use crate::util::{self, sanitize_terminal_text};
use std::io::Read;
use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// How long a `models_command` may run. A catalog may come from the network,
/// but a harness that waits for a login must not hang `mx models` for ever.
const MODELS_TIMEOUT: Duration = Duration::from_secs(30);

/// How long to wait for the last output once the command has exited: a helper
/// it left behind can keep the pipe open.
const DRAIN_TIMEOUT: Duration = Duration::from_secs(2);

/// `mx models [HARNESS] [--json]`: the harness's model names, from its
/// `models_command` when configured, else its static `models` list.
pub(crate) fn cmd_models(root: &Path, cfg: &Config, args: &[String]) -> Result<i32, String> {
    let mut json = false;
    let mut harness = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => {
                json = true;
                i += 1;
            }
            other if !other.starts_with('-') && harness.is_none() => {
                harness = Some(other.to_string());
                i += 1;
            }
            other => {
                return Err(format!(
                    "unknown argument `{}`; usage: mx models [HARNESS] [--json]",
                    util::display_safe(other, false)
                ))
            }
        }
    }
    let name = harness.unwrap_or_else(|| cfg.general.default_harness.clone());
    let harness = resolve_harness(cfg, &name)?;
    let models = harness_models(root, harness)?;
    if json {
        let list = models
            .iter()
            .map(|m| registry::json_string(m))
            .collect::<Vec<_>>()
            .join(",");
        println!(
            r#"{{"harness":{},"models":[{}]}}"#,
            registry::json_string(&harness.name),
            list
        );
        return Ok(0);
    }
    if models.is_empty() {
        println!(
            "{}: no models known; {}",
            util::display_safe(&harness.name, false),
            if harness.models_command.is_empty() {
                "set models = [\"...\"] or models_command = [\"...\"] in its [harnesses.NAME] table"
            } else {
                "its models_command printed nothing"
            }
        );
        return Ok(0);
    }
    for model in &models {
        println!("{}", sanitize_terminal_text(model));
    }
    Ok(0)
}
/// Resolve a harness by name, listing the known ones when it is unknown.
pub(crate) fn resolve_harness<'a>(
    cfg: &'a Config,
    name: &str,
) -> Result<&'a crate::config::Harness, String> {
    let harness = cfg.harness(name).ok_or_else(|| {
        format!(
            "no harness `{}` configured (known: {})",
            util::display_safe(name, false),
            cfg.enabled_harnesses()
                .map(|h| util::display_safe(&h.name, false))
                .collect::<Vec<_>>()
                .join(", ")
        )
    })?;
    match harness.unusable() {
        Some(why) => Err(why),
        None => Ok(harness),
    }
}

/// The harness's `models_command` as this machine must run it. The built-in one
/// names the built-in binary, so a configured `command` takes its place; a
/// `models_command` the user wrote is run verbatim.
fn models_argv(root: &Path, harness: &crate::config::Harness) -> Vec<String> {
    let mut argv = harness.models_command.clone();
    let builtin = crate::harness::exact(&harness.name).map(|b| b.spec);
    if let (Some(spec), Some(binary)) = (builtin, argv.first_mut()) {
        if harness.models_command == spec.models_command && binary == spec.command {
            if let Some(command) = crate::worker::harness_binary(harness, root) {
                *binary = command;
            }
        }
    }
    argv
}

/// A harness's model names: its `models_command` output when configured and
/// non-empty, else its static list. A command that fails is reported, and is an
/// error only when there is no static list to answer with. A `models_json_key` turns the output into
/// JSON and collects that object key in document order (OMP's `models --json`
/// prints a table of objects, each with a `selector`); a `models_column` reads
/// that field from each line of a text table (unharnessed), after dropping
/// `models_skip_lines` header lines.
fn harness_models(root: &Path, harness: &crate::config::Harness) -> Result<Vec<String>, String> {
    if harness.models_command.is_empty() {
        return Ok(harness.models.clone());
    }
    let stdout = match run_models_command(&models_argv(root, harness), MODELS_TIMEOUT) {
        Ok(Some(stdout)) => stdout,
        Ok(None) => return Ok(harness.models.clone()),
        Err(e) if harness.models.is_empty() => return Err(e),
        Err(e) => {
            crate::log::warning(
                "models",
                &format!("{e}; showing the static models list instead"),
            );
            return Ok(harness.models.clone());
        }
    };
    let models = if !harness.models_json_key.is_empty() {
        json_key_values(&stdout, &harness.models_json_key)
    } else if harness.models_column > 0 {
        table_column(&stdout, harness.models_column, harness.models_skip_lines)
    } else {
        stdout
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
    };
    Ok(if models.is_empty() {
        harness.models.clone()
    } else {
        models
    })
}

/// The `column`-th whitespace-separated field of each line, for harnesses that
/// print a table instead of one name per line. `skip` drops that many leading
/// lines (the header row). A line without such a field is ignored, and a name
/// already collected is not repeated.
fn table_column(text: &str, column: usize, skip: usize) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in text.lines().skip(skip) {
        let Some(value) = column
            .checked_sub(1)
            .and_then(|index| line.split_whitespace().nth(index))
        else {
            continue;
        };
        if !out.iter().any(|seen| seen == value) {
            out.push(value.to_string());
        }
    }
    out
}

/// Every string value stored under `key` in a JSON document, in document
/// order, at any depth. A document mx cannot parse yields no names rather
/// than an error: the harness's own table is not a contract.
fn json_key_values(text: &str, key: &str) -> Vec<String> {
    fn push_unique(out: &mut Vec<String>, value: &str) {
        if !out.iter().any(|seen| seen == value) {
            out.push(value.to_string());
        }
    }
    fn walk(value: &registry::Json, key: &str, out: &mut Vec<String>) {
        match value {
            registry::Json::Object(items) => {
                // The key may hold one string (OMP's per-model `selector`) or
                // the whole catalog as an array (fx's `ids`).
                if let Some(value) = items.iter().find(|(k, _)| k == key).map(|(_, v)| v) {
                    match value {
                        registry::Json::String(s) => push_unique(out, s),
                        registry::Json::Array(entries) => {
                            for entry in entries {
                                if let Some(s) = entry.as_str() {
                                    push_unique(out, s);
                                }
                            }
                        }
                        _ => {}
                    }
                }
                for (_, child) in items {
                    walk(child, key, out);
                }
            }
            registry::Json::Array(items) => {
                for child in items {
                    walk(child, key, out);
                }
            }
            _ => {}
        }
    }
    let Ok(value) = registry::Json::parse(text.trim()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    walk(&value, key, &mut out);
    out
}

/// Run a harness's `models_command` and return its stdout. stderr is only
/// surfaced on failure: harness CLIs chatter, and `mx models` reports names.
/// An argv array, so no shell ever re-splits it.
fn run_models_command(argv: &[String], timeout: Duration) -> Result<Option<String>, String> {
    let Some((binary, rest)) = argv.split_first() else {
        return Ok(None);
    };
    let cannot_run =
        |e: std::io::Error| format!("cannot run `{}`: {}", util::display_safe(binary, false), e);
    let child = Command::new(binary)
        .args(rest)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(cannot_run)?;
    let Some(output) = wait_bounded(child, timeout).map_err(cannot_run)? else {
        return Err(format!(
            "`{}` did not answer within {}s",
            util::display_safe(binary, false),
            timeout.as_secs()
        ));
    };
    if !output.status.success() {
        return Err(format!(
            "`{}` failed: {}",
            util::display_safe(binary, false),
            sanitize_terminal_text(&String::from_utf8_lossy(&output.stderr))
                .lines()
                .take(3)
                .collect::<Vec<_>>()
                .join(" | ")
        ));
    }
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    Ok(if stdout.trim().is_empty() {
        None
    } else {
        Some(stdout)
    })
}

/// Wait for `child` at most `timeout`, draining both pipes on their own threads
/// so a large catalog cannot block it. `None` when the deadline killed it.
fn wait_bounded(mut child: Child, timeout: Duration) -> std::io::Result<Option<Output>> {
    fn drain<R: Read + Send + 'static>(pipe: Option<R>) -> mpsc::Receiver<Vec<u8>> {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut pipe) = pipe {
                let _ = pipe.read_to_end(&mut buf);
            }
            let _ = tx.send(buf);
        });
        rx
    }
    let stdout = drain(child.stdout.take());
    let stderr = drain(child.stderr.take());
    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    Ok(Some(Output {
        status,
        stdout: stdout.recv_timeout(DRAIN_TIMEOUT).unwrap_or_default(),
        stderr: stderr.recv_timeout(DRAIN_TIMEOUT).unwrap_or_default(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wedged_models_command_is_given_up_on() {
        let argv = ["sleep".to_string(), "30".to_string()];
        let err = run_models_command(&argv, Duration::from_millis(100)).unwrap_err();
        assert!(err.contains("did not answer"), "{err}");
    }

    #[test]
    fn the_builtin_models_command_runs_the_configured_binary() {
        let root = Path::new("/tmp");
        let mut omp = Config::default().harness("omp").unwrap().clone();
        assert_eq!(models_argv(root, &omp), ["omp", "models", "--json"]);
        omp.command = "/opt/omp".to_string();
        assert_eq!(models_argv(root, &omp), ["/opt/omp", "models", "--json"]);
        // A command the user wrote is the user's, even when it names `omp`.
        omp.models_command = vec!["omp".to_string(), "list".to_string()];
        assert_eq!(models_argv(root, &omp), ["omp", "list"]);
    }
}
