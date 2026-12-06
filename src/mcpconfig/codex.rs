//! Codex wiring: a per-worker `--profile` layer carrying the project trust
//! entry, the `-c` overrides that register the mx MCP server, and the
//! `config.toml` rewrite that keeps `developer_instructions` at the root.
use std::path::{Path, PathBuf};

use crate::harness::HarnessCtx;
use crate::util::{atomic_write_durable, display_safe};

use super::capabilities::{enabled_tools_toml, TOOL_TIMEOUT_SEC};
use super::common::{session_key, toml_string};
use super::setup::McpSetup;

/// `$CODEX_HOME`, or `~/.codex` when it is unset.
pub(crate) fn codex_home() -> Result<PathBuf, String> {
    let home = std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".codex")))
        .ok_or("cannot locate CODEX_HOME or HOME")?;
    crate::util::ensure_dir(&home).map_err(|e| {
        format!(
            "cannot create {}: {}",
            display_safe(&home.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })?;
    Ok(home)
}

/// Name of the per-worker Codex profile layer, or `None` for an install or
/// preview call that has no worker identity.
pub(crate) fn codex_profile_name(worker: &str, root: &Path) -> Option<String> {
    if worker.trim().is_empty() {
        return None;
    }
    Some(format!(
        "mx-{}",
        crate::util::slugify(&session_key(worker, root))
    ))
}

/// Write the profile layer Codex loads with `--profile`. It carries the
/// project trust entry; without it a fresh directory stops on "Trust this
/// folder?" and never runs the task. Returns the file that was written.
pub fn write_codex_profile(
    root: &Path,
    worker: &str,
    dir: &Path,
) -> Result<Option<PathBuf>, String> {
    let home = codex_home()?;
    write_codex_profile_in(&home, root, worker, dir)
}

/// Same as [`write_codex_profile`] with an explicit home, so tests never touch
/// the real `$CODEX_HOME`.
fn write_codex_profile_in(
    home: &Path,
    root: &Path,
    worker: &str,
    dir: &Path,
) -> Result<Option<PathBuf>, String> {
    let Some(profile) = codex_profile_name(worker, root) else {
        return Ok(None);
    };
    let file = home.join(format!("{}.config.toml", profile));
    let body = format!(
        "[projects.{}]\ntrust_level = \"trusted\"\n",
        toml_string(&dir.display().to_string())
    );
    crate::util::ensure_dir(home).map_err(|e| {
        format!(
            "cannot create {}: {}",
            display_safe(&home.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })?;
    // Per-worker profile layer, rewritten on every spawn from `spawn_plan` after
    // the project flock is held. Durability (temp + parent fsync) is not worth
    // holding that lock across two sync_all calls, so this write is atomic but
    // not durable: a crash just means the next spawn rewrites it.
    atomic_write_durable(&file, &body, false).map_err(|e| {
        format!(
            "cannot write {}: {}",
            display_safe(&file.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })?;
    Ok(Some(file))
}

/// The mx server must run as a child of this worker's session so it inherits
/// MX_AGENT and records the right parent. That requires a per-invocation
/// config, which makes Codex run embedded: say so explicitly with `--no-daemon`
/// to avoid the shared-server warning. A worker also gets a private profile
/// layer carrying the project trust entry that suppresses Codex's "Trust this
/// folder?" prompt: no launch flag disables that prompt, and a `-c` override was
/// not enough. The file is written by the launch path (worker::spawn), so
/// install and inspection never touch the user's CODEX_HOME.
pub(crate) fn codex_setup(ctx: &HarnessCtx) -> Result<McpSetup, String> {
    let mx_s = ctx.mx();
    let profile = codex_profile_name(ctx.worker, ctx.root);
    let profile_args = match profile {
        Some(name) => vec!["--profile".into(), name],
        None => vec![],
    };
    let socket_arg = if ctx.socket.trim().is_empty() {
        String::new()
    } else {
        format!(",\"--socket\",{}", toml_string(ctx.socket))
    };
    let args = format!(
        // No `env` table: MCP servers must inherit the worker's environment so
        // MX_AGENT (the parent) survives. Declaring env replaces it, which
        // silently flattened the tree.
        // `default_tools_approval_mode = "approve"` only matters when the worker
        // runs with an approval policy that can prompt. A worker launched with
        // `-a never` (mx's default) never asks.
        "mcp_servers.mx={{command={},args=[\"mcp\"{},\"--self\",{}{}],startup_timeout_sec=10,tool_timeout_sec={},enabled_tools={},default_tools_approval_mode=\"approve\"}}",
        toml_string(&mx_s),
        socket_arg,
        toml_string(ctx.worker),
        if ctx.parent.trim().is_empty() {
            String::new()
        } else {
            format!(",\"--parent\",{}", toml_string(ctx.parent))
        },
        TOOL_TIMEOUT_SEC,
        enabled_tools_toml(ctx.policy),
    );
    Ok(McpSetup {
        args: [
            vec!["--no-daemon".into()],
            profile_args,
            vec![
                "-c".into(),
                args,
                "-c".into(),
                "approval_policy=\"never\"".into(),
            ],
        ]
        .concat(),
        files: vec![],
    })
}

/// True when a TOML table header names the mx server exactly, so a different
/// server whose name merely starts with `mx` (`[mcp_servers.mx-backup]`) is
/// kept. A trailing comment and quoted keys are accepted.
fn is_mx_server_table(trimmed: &str) -> bool {
    let Some(inner) = trimmed.strip_prefix('[') else {
        return false;
    };
    let Some(end) = inner.find(']') else {
        return false;
    };
    inner[..end]
        .trim()
        .chars()
        .filter(|c| *c != '"')
        .eq("mcp_servers.mx".chars())
}

/// Rewrite a Codex config so the mx table is current and
/// `developer_instructions` sits at the root, before any table header.
///
/// TOML binds a key to the last opened table: writing the key at EOF put it
/// under `[mcp_servers.mx]`, where Codex ignored it.
pub(crate) fn rewrite_codex_config(existing: &str, mcp_block: &str, note: &str) -> String {
    // Keep the file's structure intact: root keys stay before the first table,
    // comments stay where they are, and only the mx table plus any
    // developer_instructions line are replaced.
    let mut kept: Vec<String> = Vec::new();
    let mut skipping_mx = false;
    let mut first_table = None;
    let mut lines = existing.lines().peekable();
    while let Some(line) = lines.next() {
        let trimmed = line.trim();
        let drop_di = !skipping_mx
            && (trimmed.split('=').next().map(str::trim) == Some("developer_instructions")
                || trimmed.contains("mcp_servers.mx.developer_instructions"));
        // Track multi-line TOML values ("""…""" / '''…''') for ANY key, not
        // just developer_instructions. A `[mcp_servers.mx]` line inside a
        // multi-line string must not be mistaken for a table header, or the
        // rewrite drops everything down to the next real header and corrupts
        // the file.
        if let Some(rest) = trimmed.split_once('=').map(|(_, v)| v.trim_start()) {
            if rest.starts_with("\"\"\"") || rest.starts_with("'''") {
                let delim = &rest[..3];
                let closed = rest.len() > 3 && rest[3..].contains(delim);
                if !closed {
                    for next in lines.by_ref() {
                        if !skipping_mx && !drop_di {
                            kept.push(next.to_string());
                        }
                        if next.contains(delim) {
                            break;
                        }
                    }
                }
            }
        }
        if trimmed.starts_with('[') {
            skipping_mx = is_mx_server_table(trimmed);
            if !skipping_mx && first_table.is_none() {
                first_table = Some(kept.len());
            }
            if skipping_mx {
                continue;
            }
            kept.push(line.to_string());
            continue;
        }
        if skipping_mx || drop_di {
            continue;
        }
        kept.push(line.to_string());
    }
    while kept.last().map(|l| l.trim().is_empty()).unwrap_or(false) {
        kept.pop();
    }
    let note_line = format!("developer_instructions = {}", toml_string(note));
    match first_table {
        Some(idx) => {
            kept.insert(idx, note_line);
            kept.insert(idx + 1, String::new());
        }
        None => {
            if !kept.is_empty() {
                kept.push(String::new());
            }
            kept.push(note_line);
        }
    }
    let mut out = kept.join("\n");
    // Collapse the blank runs introduced by removing the old table in a single
    // pass: keep at most two consecutive newlines, dropping the rest. This is
    // equivalent to repeatedly replacing "\n\n\n" with "\n\n" without the
    // quadratic re-scan of the whole buffer each round.
    {
        let mut collapsed = String::with_capacity(out.len());
        let mut run = 0u32;
        for ch in out.chars() {
            if ch == '\n' {
                run += 1;
                if run <= 2 {
                    collapsed.push(ch);
                }
            } else {
                run = 0;
                collapsed.push(ch);
            }
        }
        out = collapsed;
    }
    out.push_str("\n\n");
    out.push_str(mcp_block.trim_start_matches('\n').trim_end());
    out.push('\n');
    out
}

#[cfg(test)]
mod tests {
    use super::super::capabilities::prompt_note;
    use super::super::setup::setup_in;
    use super::*;

    #[test]
    fn codex_setup_inherits_worker_env() {
        let root = crate::util::TempRoot::new("mcpx");
        let setup = setup_in(
            &root,
            "codex",
            "",
            "",
            &root,
            "",
            &crate::policy::ToolPolicy::all(),
        )
        .unwrap();
        // Declaring `env` replaces the inherited environment, which drops
        // MX_AGENT and flattens the worker tree. Keep the table env-free.
        let joined = setup.args.join(" ");
        assert!(joined.contains("--no-daemon"), "{joined}");
        assert!(
            !joined.contains("env="),
            "the MCP server must inherit env: {joined}"
        );
        assert!(joined.contains("default_tools_approval_mode"), "{joined}");
    }

    #[test]
    fn codex_setup_passes_identity_timeout_and_shared_tools() {
        let root = crate::util::TempRoot::new("mcpid");
        let parented = setup_in(
            &root,
            "codex",
            "child",
            "parent",
            &root,
            "",
            &crate::policy::ToolPolicy::all(),
        )
        .unwrap();
        let joined = parented.args.join(" ");
        assert!(joined.contains("\"--self\",\"child\""), "{joined}");
        assert!(joined.contains("\"--parent\",\"parent\""), "{joined}");
        assert!(
            joined.contains(&format!("tool_timeout_sec={}", TOOL_TIMEOUT_SEC)),
            "{joined}"
        );
        for name in crate::mcpconfig::TOOL_NAMES
            .iter()
            .copied()
            .chain(std::iter::once(crate::mcpconfig::FEEDBACK_TOOL))
        {
            assert!(
                joined.contains(&format!("\"{}\"", name)),
                "{} missing: {joined}",
                name
            );
        }
        assert!(!joined.contains("back_to_orchestrator"), "{joined}");

        let unparented = setup_in(
            &root,
            "codex",
            "",
            "",
            &root,
            "",
            &crate::policy::ToolPolicy::all(),
        )
        .unwrap();
        let joined = unparented.args.join(" ");
        assert!(!joined.contains("--parent"), "{joined}");
        assert!(joined.contains("\"--self\",\"\""), "{joined}");
    }

    #[test]
    fn codex_profile_carries_the_project_trust_entry() {
        let home = crate::util::TempRoot::new("profhome");
        let root = crate::util::TempRoot::new("proj");
        let file = write_codex_profile_in(&home, &root, "reviewer", &root)
            .unwrap()
            .expect("a worker must get a profile");
        let body = std::fs::read_to_string(&file).unwrap();
        let project = root.path().display().to_string();
        assert_eq!(
            body,
            format!(
                "[projects.{}]\ntrust_level = \"trusted\"\n",
                toml_string(&project)
            )
        );
        // An install/preview call has no worker identity and writes nothing.
        assert!(write_codex_profile_in(&home, &root, "", &root)
            .unwrap()
            .is_none());
    }

    #[test]
    fn codex_setup_uses_the_profile_and_never_writes_it() {
        let root = crate::util::TempRoot::new("prof-setup");
        let setup = setup_in(
            &root,
            "codex",
            "child",
            "parent",
            &root,
            "",
            &crate::policy::ToolPolicy::all(),
        )
        .unwrap();
        let joined = setup.args.join(" ");
        assert!(joined.contains("--profile mx-child"), "{joined}");
        assert!(
            setup.files.is_empty(),
            "setup must not create CODEX_HOME files"
        );
    }

    #[test]
    fn codex_pins_the_worker_tmux_socket() {
        let root = crate::util::TempRoot::new("mcpsockx");
        let setup = setup_in(
            &root,
            "codex",
            "child",
            "parent",
            &root,
            "mx-socket",
            &crate::policy::ToolPolicy::all(),
        )
        .unwrap();
        let joined = setup.args.join(" ");
        assert!(joined.contains("\"--socket\",\"mx-socket\""), "{joined}");
    }

    /// The exact note mx ships, through the exact serializer, back through the
    /// exact string parser the config loader uses. `codex_note_stays_on_one_line`
    /// only proves the note has no newline; this proves a Codex session actually
    /// reads back the rule rather than a truncated or mis-escaped string.
    #[test]
    fn the_shipped_note_survives_the_codex_round_trip() {
        let note = prompt_note();
        let out = rewrite_codex_config(
            "model = \"x\"\n",
            "\n[mcp_servers.mx]\ncommand = \"mx\"\n",
            &note,
        );
        let line = out
            .lines()
            .find_map(|l| l.strip_prefix("developer_instructions = "))
            .expect("the note line is gone");
        assert_eq!(
            crate::config::unquote(line).unwrap(),
            note,
            "the Codex note does not survive its own TOML quoting"
        );
    }

    #[test]
    fn developer_instructions_stay_at_root() {
        let existing = "model = \"x\"\n\n[features]\nhooks = true\n\n[history]\npersist = true\n";
        let out = rewrite_codex_config(existing, "\n[mcp_servers.mx]\ncommand = \"mx\"\n", "NOTE");
        let root_part = out.split("\n[").next().unwrap();
        assert!(
            root_part.contains("developer_instructions = \"NOTE\""),
            "{out}"
        );
        assert!(out.contains("[features]"));
        assert!(out.contains("[history]"));
        assert!(out.contains("[mcp_servers.mx]"));
        // The note must not appear inside any table.
        let in_tables = out.split("\n[").skip(1).collect::<Vec<_>>().join("\n[");
        assert!(!in_tables.contains("developer_instructions"), "{out}");
    }

    #[test]
    fn misplaced_mx_instructions_are_removed() {
        let existing = "[mcp_servers.mx]\ncommand = \"old\"\ndeveloper_instructions = \"old\"\n\n[features]\nhooks = true\n";
        let out = rewrite_codex_config(existing, "\n[mcp_servers.mx]\ncommand = \"mx\"\n", "NOTE");
        assert_eq!(out.matches("developer_instructions").count(), 1, "{out}");
        assert!(out.contains("[features]"));
    }

    #[test]
    fn rewrite_is_idempotent() {
        let existing = "model = \"x\"\n\n[tui]\npet = \"cat\"\n";
        let block = "\n[mcp_servers.mx]\ncommand = \"mx\"\n";
        let once = rewrite_codex_config(existing, block, "NOTE");
        let twice = rewrite_codex_config(&once, block, "NOTE");
        assert_eq!(once, twice);
        assert_eq!(twice.matches("[mcp_servers.mx]").count(), 1);
        assert_eq!(twice.matches("developer_instructions").count(), 1);
        let root = twice.split("\n[").next().unwrap();
        assert!(root.contains("developer_instructions"));
    }

    /// `[mcp_servers.mx-backup]` is another server: only the exact `mx` table
    /// is mx's to replace.
    #[test]
    fn a_similarly_named_server_is_kept() {
        let existing = "[mcp_servers.mx-backup]\ncommand = \"backup\"\n\n[mcp_servers.mx]\ncommand = \"old\"\n";
        let out = rewrite_codex_config(existing, "\n[mcp_servers.mx]\ncommand = \"mx\"\n", "NOTE");
        assert!(out.contains("[mcp_servers.mx-backup]"), "{out}");
        assert!(out.contains("command = \"backup\""), "{out}");
        assert_eq!(out.matches("[mcp_servers.mx]").count(), 1, "{out}");
        assert!(!out.contains("command = \"old\""), "{out}");
    }

    /// A `[mcp_servers.mx]` line living inside a multi-line TOML string is data,
    /// not a table header. Treating it as a header flipped skipping_mx and
    /// dropped everything to the next header, corrupting the file. A key whose
    /// name merely starts with `developer_instructions` must also survive.
    #[test]
    fn multiline_value_and_prefixed_key_survive() {
        let existing = "model = \"x\"\n\
prompt = \"\"\"\n\
[mcp_servers.mx]\n\
not a real table\n\
\"\"\"\n\
developer_instructions_extra = \"keep me\"\n\
\n\
[features]\n\
hooks = true\n";
        let out = rewrite_codex_config(existing, "\n[mcp_servers.mx]\ncommand = \"mx\"\n", "NOTE");
        assert!(out.contains("[features]"), "{out}");
        assert!(out.contains("hooks = true"), "{out}");
        assert!(
            out.contains("developer_instructions_extra = \"keep me\""),
            "{out}"
        );
        assert!(out.contains("not a real table"), "{out}");
        // Only the freshly written note remains as developer_instructions.
        assert_eq!(out.matches("developer_instructions =").count(), 1, "{out}");
        assert_eq!(out.matches("[mcp_servers.mx]").count(), 2, "{out}");
    }
}
