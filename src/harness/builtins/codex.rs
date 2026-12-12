//! Codex: the launch spec and the driver.
//!
//! A worker runs unattended (`-a never`, `-s workspace-write`, scrollback
//! kept), so the spawn plan writes the per-worker `--profile` layer carrying
//! the project trust entry: without it a fresh directory stops on "Trust this
//! folder?" and never runs the task. mx registers no MCP server and installs
//! no MCP wiring: a worker is controlled through the CLI only.
//!
//! Everything Codex-specific lives here: the launch spec, the driver (spawn
//! plan and `mx install`), the trust-profile writer, and the read-only global
//! config probe doctor still consumes.
use std::path::{Path, PathBuf};

use crate::harness::ctx::{HarnessCtx, HarnessDriver, SpawnPlan};
use crate::mcpconfig::common::{session_key, toml_string};
use crate::mcpconfig::install::install_result;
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
    wiring_path: None,
};

struct Driver;

impl HarnessDriver for Driver {
    fn spawn_plan(&self, ctx: &HarnessCtx<'_>) -> Result<SpawnPlan, String> {
        // Codex asks "Trust this folder?" on a directory it has not seen and
        // stops there. The prompt only disappears when the trust entry is in an
        // effective config layer, so the launch owns writing it - and passes
        // the `--profile` that loads it, which used to ride on the MCP args.
        write_codex_profile(ctx.root, ctx.worker, ctx.dir)?;
        Ok(SpawnPlan {
            args: codex_profile_args(ctx.worker, ctx.root),
        })
    }

    fn install(&self, _name: &str, root: &Path) -> Result<Vec<PathBuf>, String> {
        // The project instruction block and nothing else. The shared
        // `~/.codex/config.toml` is not touched: it is the user's, and mx no
        // longer registers a server in it.
        install_result(root, vec![], "AGENTS.md")
    }
}

/// The `--profile` arguments that load the per-worker trust layer, empty when
/// the launch has no worker identity (an install or a preview).
fn codex_profile_args(worker: &str, root: &Path) -> Vec<String> {
    match codex_profile_name(worker, root) {
        Some(name) => vec!["--profile".to_string(), name],
        None => vec![],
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

#[cfg(test)]
mod tests {
    use super::*;

    /// The trust profile is only effective when the launch loads it: the
    /// `--profile` arguments moved from the removed MCP wiring into the
    /// spawn plan, and stay empty without a worker identity.
    #[test]
    fn codex_profile_args_name_the_scoped_profile() {
        let root = crate::util::TempRoot::new("profargs");
        let args = codex_profile_args("reviewer", &root);
        let expected = codex_profile_name("reviewer", &root).expect("a worker gets a profile");
        assert_eq!(args, vec!["--profile".to_string(), expected]);
        assert!(
            codex_profile_args("", &root).is_empty(),
            "an install or preview has no worker to name"
        );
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

}
