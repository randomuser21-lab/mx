//! Codex wiring: a per-worker `--profile` layer carrying the project trust
//! entry, the `-c` overrides that register the mx MCP server, and the
//! `config.toml` rewrite that keeps `developer_instructions` at the root.
//!
//! Everything Codex-specific lives here: the launch spec, the driver (spawn
//! plan, MCP wiring, `mx install`) and the doctor wiring path.
use std::path::{Path, PathBuf};

use crate::harness::ctx::{HarnessCtx, HarnessDriver, SpawnPlan};
use crate::mcpconfig::capabilities::{enabled_tools_toml, prompt_note, TOOL_TIMEOUT_SEC};
use crate::mcpconfig::common::{session_key, toml_string};
use crate::mcpconfig::install::install_result;
use crate::mcpconfig::setup::McpSetup;
use crate::util::{atomic_write_durable, display_safe};

use super::{Builtin, HarnessSpec};

const SPEC: HarnessSpec = HarnessSpec {
    name: "codex",
    label: "Codex",
    command: "codex",
    // A worker must run unattended, and it must keep its scrollback: Codex's
    // alternate screen leaves the tmux history empty, which blinds `mx worker
    // capture`, `read_worker` and the wait heuristic.
    args: &["-a", "never", "-s", "workspace-write", "--no-alt-screen"],
    prompt: "{task}",
    // A worker launched by mx needs the brief in its own argv: the installed
    // config is shared, while the brief names the worker and the project.
    // --no-daemon makes the -c explicit so Codex does not warn about embedded
    // mode.
    brief_args: &["-c", "developer_instructions={brief}"],
    resume_args: &[],
    // Codex takes -m/--model on the command line; it lists no models itself, so
    // none are shipped here.
    model_args: &["--model", "{model}"],
    models: &[],
    models_command: &[],
    models_json_key: "",
    models_column: 0,
    models_skip_lines: 0,
};

pub(crate) static BUILTIN: Builtin = Builtin {
    spec: &SPEC,
    aliases: &[],
    driver: &Driver,
    wiring_path: Some(wiring_path),
};

/// Codex's persistent wiring is the *global* `~/.codex/config.toml`
/// `mx install codex` rewrites (HA-03). It used to be `None`, so doctor
/// reported n/a while a stale mx binary in that shared file made every
/// Codex session on the machine call a dead path. The scope is spelled
/// `global`: the file is not project wiring, and doctor's stale-binary
/// check keys off it.
fn wiring_path(_root: &Path) -> (&'static str, PathBuf) {
    ("global", codex_config_path())
}

struct Driver;

impl HarnessDriver for Driver {
    fn spawn_plan(&self, ctx: &HarnessCtx<'_>) -> Result<SpawnPlan, String> {
        // Codex asks "Trust this folder?" on a directory it has not seen and
        // stops there. The prompt only disappears when the trust entry is in an
        // effective config layer, so the launch owns writing it.
        write_codex_profile(ctx.root, ctx.worker, ctx.dir)?;
        Ok(SpawnPlan::default())
    }

    fn setup_mcp(&self, ctx: &HarnessCtx<'_>) -> Result<McpSetup, String> {
        let mx_s = HarnessCtx::mx();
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

    fn install(&self, _name: &str, root: &Path) -> Result<Vec<PathBuf>, String> {
        let home = codex_home()?;
        let config = home.join("config.toml");
        let mx = crate::mcpconfig::mx_binary().display().to_string();
        let block = format!(
            // `approve` is inert under an `approval_policy = "never"` worker; it
            // still guards a globally installed server running with an interactive
            // policy.
            // No `--root`: this file is the *global* Codex config, so a pinned
            // root sent every Codex session on the machine to the registry of the
            // directory where mx install first ran. Codex gives the stdio child its
            // own working directory, and `mx mcp` then walks up to the nearest
            // project.
            "\n[mcp_servers.mx]\ncommand = {}\nargs = [\"mcp\"]\nstartup_timeout_sec = 10\ntool_timeout_sec = {}\nenabled_tools = {}\ndefault_tools_approval_mode = \"approve\"\n",
            toml_string(&mx),
            TOOL_TIMEOUT_SEC,
            enabled_tools_toml(&crate::policy::ToolPolicy::all()),
        );
        // Global Codex config shared by every session: global lock.
        let _lock = crate::mcpconfig::common::lock_config(&config, true)?;
        let existing = crate::mcpconfig::common::read_or_empty(&config)?;
        let note = prompt_note();
        // HA-04: the rewrite below substitutes the mx prompt note for any
        // root `developer_instructions` the user already had in this
        // *global* config. That value is the user's, shared by every
        // Codex session on the machine, so replacing it must never be
        // silent: back the whole file up first (aborting the install if
        // the backup cannot be written) and warn through the log. A
        // re-install whose note is already current replaces nothing and
        // backs nothing up.
        if root_developer_instructions(&existing).is_some_and(|old| old.as_str() != note.as_str()) {
            let backup = backup_codex_config(&config, &existing)?;
            crate::log::warning(
                "install",
                &format!(
                    "replacing developer_instructions in {}: previous config backed up to {}",
                    display_safe(&config.display().to_string(), false),
                    display_safe(&backup.display().to_string(), false)
                ),
            );
        }
        // `developer_instructions` is a ROOT key: it must appear before the
        // first [table], otherwise TOML binds it to that table and Codex
        // ignores it as mcp_servers.mx.developer_instructions.
        let body = rewrite_codex_config(&existing, &block, &note);
        crate::util::atomic_write(&config, &body).map_err(|e| {
            format!(
                "cannot write {}: {}",
                display_safe(&config.display().to_string(), false),
                display_safe(&e.to_string(), false)
            )
        })?;
        install_result(root, vec![config], "AGENTS.md")
    }
}

/// The global Codex config path, resolved read-only: `$CODEX_HOME` when
/// set and non-empty, else `~/.codex/config.toml`. Unlike [`codex_home`]
/// this creates nothing, so doctor can name the file (HA-03) without
/// minting a `~/.codex` directory as a side effect of a probe.
pub(crate) fn codex_config_path() -> PathBuf {
    let home = std::env::var_os("CODEX_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| crate::util::home_dir().map(|home| home.join(".codex")))
        .unwrap_or_else(|| PathBuf::from(".codex"));
    home.join("config.toml")
}

/// `$CODEX_HOME`, or `~/.codex` when it is unset, without creating anything.
///
/// The purge path resolves the home this way: forgetting a worker must never
/// create a `~/.codex` directory on a host where Codex was never launched.
fn codex_home_path() -> Option<PathBuf> {
    std::env::var_os("CODEX_HOME").map(PathBuf::from).or_else(|| {
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".codex"))
    })
}

/// `$CODEX_HOME`, or `~/.codex` when it is unset.
pub(crate) fn codex_home() -> Result<PathBuf, String> {
    let home = codex_home_path().ok_or("cannot locate CODEX_HOME or HOME")?;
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
///
/// Scoped by project root through [`session_key`]: the same worker name
/// in two projects gets two profile files, so neither spawn overwrites
/// the other's trust entry nor forget purges it. Before this scoping the
/// name was the global `mx-<worker>`, shared by every project.
pub(crate) fn codex_profile_name(worker: &str, root: &Path) -> Option<String> {
    if worker.trim().is_empty() {
        return None;
    }
    Some(format!(
        "mx-{}",
        crate::util::slugify(&session_key(worker, root))
    ))
}

/// Name of the pre-scoping global profile layer (`mx-<worker>.config.toml`
/// in `$CODEX_HOME`), or `None` when there is no worker identity. Only
/// used to retire a legacy file whose contents prove it belongs to the
/// incarnation being written or purged (see
/// [`remove_legacy_codex_profile_matching`]); current spawns never load
/// this name.
fn legacy_codex_profile_name(worker: &str) -> Option<String> {
    if worker.trim().is_empty() {
        return None;
    }
    Some(format!("mx-{}", crate::util::slugify(worker)))
}

/// The exact trust body a profile layer carries for `dir`.
fn codex_profile_body(dir: &Path) -> String {
    format!(
        "[projects.{}]\ntrust_level = \"trusted\"\n",
        toml_string(&dir.display().to_string())
    )
}

/// Remove the legacy global profile file only when its bytes are exactly
/// `body` — the trust entry the pre-scoping writer emitted for that same
/// directory. Ownership of a legacy file cannot be derived from its
/// filename (it carries no root), so a different body — another
/// project's trust entry, or a hand-edited file — is left untouched:
/// deleting it could purge the other project's profile, which is the
/// collision this scoping fixes. A file that cannot be read cannot be
/// proven ours and is likewise left. Removal failures of a proven-ours
/// file are propagated by forget; spawn ignores the result (see
/// [`write_codex_profile_in`]).
fn remove_legacy_codex_profile_matching(
    home: &Path,
    worker: &str,
    scoped: &Path,
    body: &str,
) -> Result<(), String> {
    let Some(name) = legacy_codex_profile_name(worker) else {
        return Ok(());
    };
    let legacy = home.join(format!("{name}.config.toml"));
    if legacy.as_path() == scoped {
        return Ok(());
    }
    let existing = match std::fs::read_to_string(&legacy) {
        Ok(existing) => existing,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(_) => return Ok(()),
    };
    if existing != body {
        return Ok(());
    }
    match std::fs::remove_file(&legacy) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!(
            "cannot remove {}: {}",
            display_safe(&legacy.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )),
    }
}

/// Write the profile layer Codex loads with `--profile`. It carries the
/// project trust entry; without it a fresh directory stops on "Trust this
/// folder?" and never runs the task. Returns the file that was written.
pub(crate) fn write_codex_profile(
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
    let file = home.join(format!("{profile}.config.toml"));
    let body = codex_profile_body(dir);
    crate::util::ensure_dir(home).map_err(|e| {
        format!(
            "cannot create {}: {}",
            display_safe(&home.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })?;
    atomic_write_durable(&file, &body, false).map_err(|e| {
        format!(
            "cannot write {}: {}",
            display_safe(&file.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })?;
    // Migration of the pre-scoping global profile: the scoped file just
    // written is authoritative and regenerates the same trust entry, so
    // a non-collided legacy file (bytes exactly this body's) is retired.
    // A legacy file trusting another directory is left for its owner.
    // Best effort: the scoped write already succeeded, so a cleanup
    // failure must not fail the spawn over an inert leftover.
    let _ = remove_legacy_codex_profile_matching(home, worker, &file, &body);
    Ok(Some(file))
}

/// Remove the per-worker Codex profile layer (`mx-<slug>.config.toml`) that
/// [`write_codex_profile`] created for this worker under this root (LC-10).
///
/// Ownership of the scoped profile is the derived filename alone: it
/// embeds the worker/root session key, so it can only be the file mx
/// wrote for this incarnation. The legacy global profile carries no
/// root in its name, so forget removes it only on an exact trust-body
/// match for this root (see [`purge_codex_profile_in`]). The shared
/// wiring is never touched: `~/.codex/config.toml` (the `mx install` target)
/// may hold other servers and other projects' entries. A missing file is
/// already the purged state; any other removal failure is propagated so a
/// forget never reports success over a surviving profile.
pub(crate) fn purge_codex_profile(root: &Path, worker: &str) -> Result<(), String> {
    let Some(home) = codex_home_path() else {
        return Ok(());
    };
    purge_codex_profile_in(&home, root, worker)
}

/// [`purge_codex_profile`] with an explicit home, so tests never touch the
/// real `$CODEX_HOME`.
fn purge_codex_profile_in(home: &Path, root: &Path, worker: &str) -> Result<(), String> {
    let Some(profile) = codex_profile_name(worker, root) else {
        return Ok(());
    };
    let file = home.join(format!("{profile}.config.toml"));
    match std::fs::remove_file(&file) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!(
            "cannot remove {}: {}",
            display_safe(&file.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )),
    }?;
    // Legacy global profile: retire it only when its bytes are exactly
    // the trust entry for this root (a pre-scoping worker spawned at its
    // project root, which is the default working directory). Any other
    // body may be another project's profile and is never purged here;
    // that worker's own spawn retires it on an exact match.
    remove_legacy_codex_profile_matching(home, worker, &file, &codex_profile_body(root))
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

/// The string value of a TOML basic/literal entry on one line, for the
/// comparisons above. `crate::config::unquote` would do, but it is
/// test-only; this local walk honours the escapes `toml_string` emits
/// (and the common \n/\t/\r) and stops at the closing quote, so a
/// trailing comment does not corrupt the value. An unterminated value
/// returns its fragment, which necessarily differs from any expected
/// complete value.
fn unquoted_toml_value(value: &str) -> String {
    let value = value.trim();
    if let Some(rest) = value.strip_prefix('"') {
        let mut out = String::new();
        let mut chars = rest.chars();
        while let Some(c) = chars.next() {
            match c {
                '"' => break,
                '\\' => match chars.next() {
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some('r') => out.push('\r'),
                    Some(other) => out.push(other),
                    None => out.push('\\'),
                },
                other => out.push(other),
            }
        }
        out
    } else if let Some(rest) = value.strip_prefix('\'') {
        rest.split('\'').next().unwrap_or(rest).to_string()
    } else {
        value.to_string()
    }
}

/// The root `developer_instructions` value in an existing Codex config,
/// unquoted, or `None` when the root section (everything before the
/// first table header) carries none. Multi-line values belonging to
/// other keys are skipped whole, so a fake key inside one cannot be
/// mistaken for the root instruction; a multi-line `developer_instructions`
/// returns its first-line fragment, which necessarily differs from the
/// one-line prompt note and so still triggers the backup (HA-04).
fn root_developer_instructions(existing: &str) -> Option<String> {
    let mut multiline: Option<&'static str> = None;
    for line in existing.lines() {
        let trimmed = line.trim();
        if let Some(delim) = multiline {
            if trimmed.contains(delim) {
                multiline = None;
            }
            continue;
        }
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with('[') {
            return None;
        }
        if let Some((key, value)) = trimmed.split_once('=') {
            if key.trim() == "developer_instructions" {
                return Some(unquoted_toml_value(value));
            }
            let value = value.trim_start();
            for delim in ["\"\"\"", "'''"] {
                if value.starts_with(delim) && !(value.len() > 3 && value[3..].contains(delim)) {
                    multiline = Some(delim);
                }
            }
        }
    }
    None
}

/// Back up the current global Codex config next to itself under a
/// timestamped name (`config.toml.bak-<secs>-<pid>`), before an install
/// rewrites it (HA-04). A failed backup is an install failure: the
/// caller aborts with the config untouched rather than overwriting the
/// user's instructions after printing a backup path that does not exist
/// (the `mx init` precedent).
fn backup_codex_config(config: &Path, existing: &str) -> Result<PathBuf, String> {
    let name = config
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("config.toml");
    let backup = config.with_file_name(format!(
        "{name}.bak-{}-{}",
        crate::util::now_secs(),
        std::process::id()
    ));
    std::fs::write(&backup, existing).map_err(|e| {
        format!(
            "cannot back up {} to {}: {}; left the Codex config untouched",
            display_safe(&config.display().to_string(), false),
            display_safe(&backup.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })?;
    Ok(backup)
}

/// The `command` of the `[mcp_servers.mx]` table in a Codex config, or
/// `None` when that table (or its command) is absent. Line-based like
/// [`rewrite_codex_config`]: only the exact mx table counts
/// (`mx-backup` is a different server), and multi-line strings are
/// skipped so a fake table header inside one cannot shadow the real
/// entry. Doctor compares the result against the running binary
/// (HA-03).
pub(crate) fn codex_mx_command(config_text: &str) -> Option<String> {
    let mut in_mx = false;
    let mut multiline: Option<&'static str> = None;
    for line in config_text.lines() {
        let trimmed = line.trim();
        if let Some(delim) = multiline {
            if trimmed.contains(delim) {
                multiline = None;
            }
            continue;
        }
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with('[') {
            in_mx = is_mx_server_table(trimmed);
            continue;
        }
        if let Some((key, value)) = trimmed.split_once('=') {
            let value = value.trim_start();
            for delim in ["\"\"\"", "'''"] {
                if value.starts_with(delim) && !(value.len() > 3 && value[3..].contains(delim)) {
                    multiline = Some(delim);
                }
            }
            if in_mx && key.trim() == "command" {
                return Some(unquoted_toml_value(value));
            }
        }
    }
    None
}

/// Why doctor should warn about the global Codex wiring (HA-03): the
/// `[mcp_servers.mx]` command in `~/.codex/config.toml` is absent or
/// names a binary other than the one running. `None` when the config
/// is current - or unreadable/absent, which doctor's plain unwired
/// line already reports and a stale warning would only repeat.
pub(crate) fn stale_codex_mx_binary() -> Option<String> {
    let config = codex_config_path();
    let text = std::fs::read_to_string(&config).ok()?;
    let expected = crate::mcpconfig::mx_binary().display().to_string();
    match codex_mx_command(&text) {
        Some(command) if command == expected => None,
        Some(command) => Some(format!(
            "mx command {command:?} is not the current binary {expected:?}"
        )),
        None => Some("no [mcp_servers.mx] command".to_string()),
    }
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
    while kept.last().is_some_and(|l| l.trim().is_empty()) {
        kept.pop();
    }
    let note_line = format!("developer_instructions = {}", toml_string(note));
    if let Some(idx) = first_table {
        kept.insert(idx, note_line);
        kept.insert(idx + 1, String::new());
    } else {
        if !kept.is_empty() {
            kept.push(String::new());
        }
        kept.push(note_line);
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
    use super::*;
    use crate::mcpconfig::capabilities::prompt_note;
    use crate::mcpconfig::setup::setup_in;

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
            joined.contains(&format!("tool_timeout_sec={TOOL_TIMEOUT_SEC}")),
            "{joined}"
        );
        for name in crate::mcpconfig::TOOL_NAMES
            .iter()
            .copied()
            .chain(std::iter::once(crate::mcpconfig::FEEDBACK_TOOL))
        {
            assert!(
                joined.contains(&format!("\"{name}\"")),
                "{name} missing: {joined}"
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
        assert!(write_codex_profile_in(&home, &root, "", &root)
            .unwrap()
            .is_none());
    }

    #[test]
    fn purge_codex_profile_removes_only_the_per_worker_file() {
        let home = crate::util::TempRoot::new("prof-purge-home");
        let root = crate::util::TempRoot::new("prof-purge-proj");
        let file = write_codex_profile_in(&home, &root, "reviewer", &root)
            .unwrap()
            .expect("a worker must get a profile");
        // Shared wiring in the same home must survive a per-worker purge.
        let shared = home.join("config.toml");
        std::fs::write(&shared, "[mcp_servers.mx]\ncommand = \"mx\"\n").unwrap();
        purge_codex_profile_in(&home, &root, "reviewer").unwrap();
        assert!(!file.exists(), "the per-worker profile survived the purge");
        assert!(shared.is_file(), "shared codex config was purged");
        // Idempotent: a second forget of the same name is already clean.
        purge_codex_profile_in(&home, &root, "reviewer").unwrap();
        purge_codex_profile_in(&home, &root, "").unwrap();
    }

    #[test]
    fn codex_profile_name_scopes_same_worker_by_root() {
        let root_a = crate::util::TempRoot::new("profname-a");
        let root_b = crate::util::TempRoot::new("profname-b");
        let name_a = codex_profile_name("reviewer", &root_a).expect("a worker gets a profile");
        let name_b = codex_profile_name("reviewer", &root_b).expect("a worker gets a profile");
        assert_ne!(
            name_a, name_b,
            "same worker name in two projects must not share a Codex profile"
        );
        assert_eq!(
            name_a,
            codex_profile_name("reviewer", &root_a).expect("a worker gets a profile"),
            "same root must give a stable profile name"
        );
        assert!(name_a.starts_with("mx-reviewer-"), "{name_a}");
        assert_ne!(
            name_a, "mx-reviewer",
            "scoped name must differ from the legacy global name"
        );
        assert!(codex_profile_name("", &root_a).is_none());
    }

    #[test]
    fn codex_profiles_same_worker_two_projects_forget_is_isolated() {
        let home = crate::util::TempRoot::new("prof-collide-home");
        let root_a = crate::util::TempRoot::new("prof-collide-a");
        let root_b = crate::util::TempRoot::new("prof-collide-b");
        let body_for = |dir: &Path| {
            format!(
                "[projects.{}]\ntrust_level = \"trusted\"\n",
                toml_string(&dir.display().to_string())
            )
        };
        let file_a = write_codex_profile_in(&home, &root_a, "reviewer", &root_a)
            .unwrap()
            .expect("a worker must get a profile");
        let file_b = write_codex_profile_in(&home, &root_b, "reviewer", &root_b)
            .unwrap()
            .expect("a worker must get a profile");
        assert_ne!(file_a, file_b, "two projects must not share one profile file");
        assert_eq!(std::fs::read_to_string(&file_a).unwrap(), body_for(&root_a));
        assert_eq!(std::fs::read_to_string(&file_b).unwrap(), body_for(&root_b));
        // Respawn in the same project regenerates the same scoped file.
        let file_a2 = write_codex_profile_in(&home, &root_a, "reviewer", &root_a)
            .unwrap()
            .expect("a worker must get a profile");
        assert_eq!(file_a, file_a2);
        // A collided legacy file (last pre-scoping writer was B) is not
        // owned by A: forgetting A must leave it and B's scoped file.
        let legacy = home.join("mx-reviewer.config.toml");
        std::fs::write(&legacy, body_for(&root_b)).unwrap();
        purge_codex_profile_in(&home, &root_a, "reviewer").unwrap();
        assert!(!file_a.exists(), "forget A must purge A's scoped profile");
        assert!(file_b.is_file(), "forget A must not purge B's profile");
        assert_eq!(
            std::fs::read_to_string(&legacy).unwrap(),
            body_for(&root_b),
            "forget A must not purge a legacy profile trusting B"
        );
        // Forgetting B removes B's scoped profile and retires the legacy
        // file trusting B's root (the default pre-scoping spawn dir).
        purge_codex_profile_in(&home, &root_b, "reviewer").unwrap();
        assert!(!file_b.exists(), "forget B must purge B's scoped profile");
        assert!(!legacy.exists(), "forget B must retire its own legacy profile");
    }

    #[test]
    fn write_codex_profile_regenerates_scoped_and_retires_only_its_own_legacy() {
        let home = crate::util::TempRoot::new("prof-legacy-home");
        let root_a = crate::util::TempRoot::new("prof-legacy-a");
        let root_b = crate::util::TempRoot::new("prof-legacy-b");
        let body_for = |dir: &Path| {
            format!(
                "[projects.{}]\ntrust_level = \"trusted\"\n",
                toml_string(&dir.display().to_string())
            )
        };
        let legacy = home.join("mx-reviewer.config.toml");
        // Non-collided legacy: it trusts this very directory, so spawn
        // regenerates that trust into the scoped file and retires it.
        std::fs::write(&legacy, body_for(&root_a)).unwrap();
        let file_a = write_codex_profile_in(&home, &root_a, "reviewer", &root_a)
            .unwrap()
            .expect("a worker must get a profile");
        assert_ne!(file_a, legacy, "spawn must write the scoped profile");
        assert_eq!(std::fs::read_to_string(&file_a).unwrap(), body_for(&root_a));
        assert!(!legacy.exists(), "spawn must retire its own legacy profile");
        // Collided legacy: last writer was B, so A's spawn leaves it.
        std::fs::write(&legacy, body_for(&root_b)).unwrap();
        let file_a2 = write_codex_profile_in(&home, &root_a, "reviewer", &root_a)
            .unwrap()
            .expect("a worker must get a profile");
        assert_eq!(file_a, file_a2);
        assert_eq!(
            std::fs::read_to_string(&legacy).unwrap(),
            body_for(&root_b),
            "spawn A must not purge a legacy profile trusting B"
        );
        // B's own spawn writes B's scoped profile and retires the legacy.
        let file_b = write_codex_profile_in(&home, &root_b, "reviewer", &root_b)
            .unwrap()
            .expect("a worker must get a profile");
        assert_ne!(file_a, file_b);
        assert_eq!(std::fs::read_to_string(&file_b).unwrap(), body_for(&root_b));
        assert!(!legacy.exists(), "spawn B must retire its own legacy profile");
        assert!(file_a.is_file(), "spawn B must not disturb A's scoped profile");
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
        let expected = codex_profile_name("child", &root).expect("a worker gets a profile");
        assert!(
            joined.contains(&format!("--profile {expected}")),
            "{joined}"
        );
        assert!(
            !joined.contains("--profile mx-child "),
            "the unscoped legacy profile name must not be passed: {joined}"
        );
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

    /// HA-04: only a root `developer_instructions` counts - one inside a
    /// table belongs to that table, and one inside a multi-line string
    /// or a comment is not a key at all.
    #[test]
    fn root_developer_instructions_only_reads_the_root_section() {
        assert_eq!(
            root_developer_instructions("developer_instructions = \"mine\"\n\n[features]\n"),
            Some("mine".to_string())
        );
        assert_eq!(
            root_developer_instructions("[features]\ndeveloper_instructions = \"x\"\n"),
            None
        );
        let multiline = "prompt = \"\"\"\ndeveloper_instructions = \"fake\"\n\"\"\"\n";
        assert_eq!(root_developer_instructions(multiline), None);
        assert_eq!(
            root_developer_instructions("# developer_instructions = \"x\"\nmodel = \"y\"\n"),
            None
        );
        assert_eq!(root_developer_instructions("model = \"y\"\n"), None);
    }

    /// HA-04: the backup is a timestamped sibling holding the exact
    /// previous bytes.
    #[test]
    fn backup_codex_config_writes_a_timestamped_copy() {
        let dir = crate::util::TempRoot::new("cxbak");
        std::fs::create_dir_all(&dir).unwrap();
        let config = dir.join("config.toml");
        let original = "developer_instructions = \"mine\"\n";
        let backup = backup_codex_config(&config, original).unwrap();
        let name = backup.file_name().unwrap().to_string_lossy().to_string();
        assert!(
            name.starts_with("config.toml.bak-"),
            "backup must be timestamped: {name}"
        );
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), original);
    }

    /// HA-03: doctor's stale-binary check reads only the exact
    /// `[mcp_servers.mx]` table - a similarly named server, another
    /// table's command, or a fake header inside a multi-line string do
    /// not count.
    #[test]
    fn codex_mx_command_reads_only_the_exact_mx_table() {
        let text = "[mcp_servers.mx-backup]\ncommand = \"backup\"\n\n[mcp_servers.mx]\ncommand = \"/old/mx\"\n";
        assert_eq!(codex_mx_command(text), Some("/old/mx".to_string()));
        assert_eq!(
            codex_mx_command("[features]\ncommand = \"x\"\n"),
            None,
            "a command outside the mx table is not the mx binary"
        );
        let faked = "prompt = \"\"\"\n[mcp_servers.mx]\ncommand = \"fake\"\n\"\"\"\n[mcp_servers.mx]\ncommand = \"real\"\n";
        assert_eq!(codex_mx_command(faked), Some("real".to_string()));
        assert_eq!(codex_mx_command("model = \"x\"\n"), None);
    }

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

    #[test]
    fn a_similarly_named_server_is_kept() {
        let existing = "[mcp_servers.mx-backup]\ncommand = \"backup\"\n\n[mcp_servers.mx]\ncommand = \"old\"\n";
        let out = rewrite_codex_config(existing, "\n[mcp_servers.mx]\ncommand = \"mx\"\n", "NOTE");
        assert!(out.contains("[mcp_servers.mx-backup]"), "{out}");
        assert!(out.contains("command = \"backup\""), "{out}");
        assert_eq!(out.matches("[mcp_servers.mx]").count(), 1, "{out}");
        assert!(!out.contains("command = \"old\""), "{out}");
    }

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
        assert_eq!(out.matches("developer_instructions =").count(), 1, "{out}");
        assert_eq!(out.matches("[mcp_servers.mx]").count(), 2, "{out}");
    }
}
