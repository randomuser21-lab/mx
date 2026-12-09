//! `mx models`: a harness's model names, from its `models_command` when
//! configured, else its static `models` list. The parsing helpers turn a
//! harness's table or JSON catalog into a flat list of names.

use crate::config::Config;
use crate::registry;
use crate::util::{self, sanitize_terminal_text};
/// `mx models [HARNESS] [--json]`: the harness's model names, from its
/// `models_command` when configured, else its static `models` list.
pub(crate) fn cmd_models(cfg: &Config, args: &[String]) -> Result<i32, String> {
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
    let models = harness_models(harness)?;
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
    cfg.harness(name).ok_or_else(|| {
        format!(
            "no harness `{}` configured (known: {})",
            util::display_safe(name, false),
            cfg.enabled_harnesses()
                .map(|h| util::display_safe(&h.name, false))
                .collect::<Vec<_>>()
                .join(", ")
        )
    })
}

/// A harness's model names: its `models_command` output when configured and
/// non-empty, else its static list. A `models_json_key` turns the output into
/// JSON and collects that object key in document order (OMP's `models --json`
/// prints a table of objects, each with a `selector`); a `models_column` reads
/// that field from each line of a text table (unharnessed), after dropping
/// `models_skip_lines` header lines.
pub(crate) fn harness_models(harness: &crate::config::Harness) -> Result<Vec<String>, String> {
    if harness.models_command.is_empty() {
        return Ok(harness.models.clone());
    }
    let Some(stdout) = run_models_command(&harness.models_command)? else {
        return Ok(harness.models.clone());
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
fn run_models_command(argv: &[String]) -> Result<Option<String>, String> {
    let Some((binary, rest)) = argv.split_first() else {
        return Ok(None);
    };
    let output = std::process::Command::new(binary)
        .args(rest)
        .output()
        .map_err(|e| format!("cannot run `{}`: {}", util::display_safe(binary, false), e))?;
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
