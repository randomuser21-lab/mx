//! `mx install <harness>`: write the integration into the harness's own
//! configuration so `mx` is available without launching through mx. Each arm
//! is idempotent and appends the project instructions file; the plugin-aware
//! [`install_for`] lets an `install` hook take over.
use std::path::{Path, PathBuf};

use crate::config::Config;
use crate::util::{atomic_write, display_safe};

use super::capabilities::{enabled_tools_toml, prompt_note, write_instructions, TOOL_TIMEOUT_SEC};
use super::claude::merge_mcp_servers_json;
use super::codex::{codex_home, rewrite_codex_config};
use super::common::{lock_config, merge_mcp_server, mx_binary, read_or_empty, toml_string};
use super::freebuff::write_freebuff_mcp_config;
use super::freepi::trust_freepi_project;
use super::fx::{fx_mcp_entry, fx_mcp_path};
use super::jcode::jcode_mcp_entry;
use super::omp::omp_extension_tracked_body;
use super::opencode::write_opencode_config;
use super::pi::{write_pi_extension, write_pi_mcp_config};
use super::prime::{merge_prime_settings, prime_settings_path};
use super::unharnessed::unharnessed_mcp_entry;

/// Write the integration into the harness's own configuration, so `mx` is
/// available there without launching through mx.
///
/// Claude gets a project `.mcp.json`, Codex an entry in CODEX_HOME/config.toml,
/// Prime its user-level `settings.json`, Pi a project extension and OMP the
/// extension under its project extension directory. All are idempotent; the
/// per-worker launch wiring stays authoritative.
pub fn install_into_harness(root: &Path, harness: &str) -> Result<Vec<PathBuf>, String> {
    let kind = crate::harness::HarnessKind::from_name(harness);
    kind.driver().install(harness, root)
}

/// The shared tail of every `install_for` arm: append the project
/// instructions file (`AGENTS.md`, or `CLAUDE.md` for Claude Code) to the
/// files a driver already produced and wrap the list for return. Each arm
/// supplies only its own files and the instructions file name.
fn install_result(
    root: &Path,
    mut files: Vec<PathBuf>,
    instructions: &str,
) -> Result<Vec<PathBuf>, String> {
    files.push(write_instructions(root, instructions)?);
    Ok(files)
}

/// The per-kind body the harness drivers call: `name` is the configured name so
/// an alias keeps its own spelling in messages, `kind` selects the integration.
pub(crate) fn install_for_kind(
    root: &Path,
    name: &str,
    kind: crate::harness::HarnessKind,
) -> Result<Vec<PathBuf>, String> {
    match kind.as_str() {
        "claude" => {
            let file = root.join(".mcp.json");
            let mx = mx_binary().display().to_string();
            // Project file: sidecar lock guards the read-merge-write.
            let _lock = lock_config(&file, false)?;
            let existing = read_or_empty(&file)?;
            let body = merge_mcp_servers_json(
                &existing,
                &mx,
                &[
                    "mcp".to_string(),
                    "--root".to_string(),
                    root.display().to_string(),
                ],
                root,
                None,
            )
            .map_err(|e| {
            format!(
                "cannot update {}: {}",
                display_safe(&file.display().to_string(), false),
                display_safe(&e.to_string(), false)
            )
        })?;
            atomic_write(&file, &body)
                .map_err(|e| format!(
            "cannot write {}: {}",
            display_safe(&file.display().to_string(), false),
            display_safe(&e.to_string(), false)
        ))?;
            // Claude Code reads CLAUDE.md as its project memory file.
            install_result(root, vec![file], "CLAUDE.md")
        }
        "prime" => {
            // Prime ignores project-scoped `mcpServers`, so the persistent
            // install has to land in the same user-level file the per-worker
            // launch uses.
            let file = prime_settings_path()?;
            crate::util::ensure_dir(file.parent().unwrap()).map_err(|e| {
                format!(
                    "cannot create {}: {}",
                    display_safe(&file.parent().unwrap().display().to_string(), false),
                    display_safe(&e.to_string(), false)
                )
            })?;
            // User-level file shared across projects: global lock.
            let _lock = lock_config(&file, true)?;
            let existing = read_or_empty(&file)?;
            let mx = mx_binary().display().to_string();
            let body = merge_prime_settings(&existing, &mx)?;
            atomic_write(&file, &body)
                .map_err(|e| format!(
            "cannot write {}: {}",
            display_safe(&file.display().to_string(), false),
            display_safe(&e.to_string(), false)
        ))?;
            install_result(root, vec![file], "AGENTS.md")
        }
        "codex" => {
            let home = codex_home()?;
            let config = home.join("config.toml");
            let mx = mx_binary().display().to_string();
            let block = format!(
                // `approve` is inert under an `approval_policy = "never"`
                // worker; it still guards a globally installed server running
                // with an interactive policy.
                // No `--root`: this file is the *global* Codex config, so a
                // pinned root sent every Codex session on the machine — in any
                // project — to the registry of the directory where mx install
                // first ran. Codex gives the stdio child its own working
                // directory, and `mx mcp` then walks up to the nearest project.
                "\n[mcp_servers.mx]\ncommand = {}\nargs = [\"mcp\"]\nstartup_timeout_sec = 10\ntool_timeout_sec = {}\nenabled_tools = {}\ndefault_tools_approval_mode = \"approve\"\n",
                toml_string(&mx),
                TOOL_TIMEOUT_SEC,
                enabled_tools_toml(&crate::policy::ToolPolicy::all()),
            );
            // Global Codex config shared by every session: global lock.
            let _lock = lock_config(&config, true)?;
            let existing = read_or_empty(&config)?;
            // `developer_instructions` is a ROOT key: it must appear before the
            // first [table], otherwise TOML binds it to that table and Codex
            // ignores it as mcp_servers.mx.developer_instructions.
            let body = rewrite_codex_config(&existing, &block, &prompt_note());
            atomic_write(&config, &body)
                .map_err(|e| {
                format!(
                    "cannot write {}: {}",
                    display_safe(&config.display().to_string(), false),
                    display_safe(&e.to_string(), false)
                )
            })?;
            install_result(root, vec![config], "AGENTS.md")
        }
        "omp" => {
            let dir = root.join(".omp").join("extensions");
            crate::util::ensure_dir(&dir)
                .map_err(|e| {
        format!(
            "cannot create {}: {}",
            display_safe(&dir.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })?;
            let file = dir.join("mx-omp.ts");
            // The tracked copy keeps the sentinel, never this machine's binary path:
            // a repository-tracked file must not bake an absolute path, and the template
            // resolves `mx` on PATH. This is the same body a spawn writes (see omp_setup).
            atomic_write(&file, &omp_extension_tracked_body())
            .map_err(|e| format!(
            "cannot write {}: {}",
            display_safe(&file.display().to_string(), false),
            display_safe(&e.to_string(), false)
        ))?;
            install_result(root, vec![file], "AGENTS.md")
        }
        "pi" => {
            // `mx install pi` is the persistent counterpart of the per-worker
            // wiring: the project MCP file is discovered by `pi mcp list`, and
            // `.pi/extensions` makes the tools available to any Pi started in
            // the project, including one launched outside mx.
            let dir = root.join(".pi").join("extensions");
            crate::util::ensure_dir(&dir)
                .map_err(|e| {
        format!(
            "cannot create {}: {}",
            display_safe(&dir.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })?;
            let file = dir.join("mx-pi.ts");
            write_pi_extension(&file, &mx_binary().display().to_string())?;
            let mcp_file = write_pi_mcp_config(root, &mx_binary().display().to_string())?;
            install_result(root, vec![file, mcp_file], "AGENTS.md")
        }
        "freepi" => {
            // free-pi refuses `-e`, so there is no extension to install. The
            // project MCP file is the whole wiring, plus the trust entry
            // without which free-pi ignores that file after asking.
            let mcp_file = write_pi_mcp_config(root, &mx_binary().display().to_string())?;
            let trust = trust_freepi_project(root)?;
            install_result(root, vec![mcp_file, trust], "AGENTS.md")
        }
        "freebuff" => {
            // Freebuff warns about untrusted `.agents` files; users run
            // `mx install freebuff` on purpose, so trust the checkout and write
            // the server list it loads from `.agents/mcp.json`.
            let mcp_file = write_freebuff_mcp_config(root, &mx_binary().display().to_string())?;
            install_result(root, vec![mcp_file], "AGENTS.md")
        }
        "fx" => {
            // fx has no approved project server file; the user-level
            // `~/.fx/mcp.json` is what a plain `fx` session loads without a
            // prompt.
            let mx = mx_binary().display().to_string();
            let entry = fx_mcp_entry(&mx);
            let mcp_file = merge_mcp_server(&fx_mcp_path()?, true, entry)?;
            install_result(root, vec![mcp_file], "AGENTS.md")
        }
        "jcode" => {
            let mx = mx_binary().display().to_string();
            let entry = jcode_mcp_entry(&mx);
            let mcp_file = merge_mcp_server(&root.join(".jcode").join("mcp.json"), false, entry)?;
            install_result(root, vec![mcp_file], "AGENTS.md")
        }
        "opencode" => {
            // OpenCode has no CLI flag that injects an MCP server for one
            // launch: the server list is read from `opencode.json`, so the
            // install writes the project file a plain `opencode` session loads.
            // Same document the per-worker wiring writes, minus the worker.
            let file = root.join("opencode.json");
            write_opencode_config(&file, &mx_binary().display().to_string(), root, root)?;
            // OpenCode has no system-prompt flag and no extension API, so the
            // brief reaches the model through the project context file.
            install_result(root, vec![file], "AGENTS.md")
        }
        "unharnessed" => {
            // Unharnessed reads project servers from `.unharnessed/settings.json`,
            // walking up from its start directory. The install writes that file
            // with no baked identity: a standalone session has no worker, and
            // `mx mcp` walks up to the nearest project on its own.
            let file = root.join(".unharnessed").join("settings.json");
            let mx = mx_binary().display().to_string();
            let args = vec!["mcp".to_string(), "--root".to_string(), root.display().to_string()];
            let entry = unharnessed_mcp_entry(&mx, &args);
            let path = merge_mcp_server(&file, false, entry)?;
            // Unharnessed discovers AGENTS.md, which carries the brief.
            install_result(root, vec![path], "AGENTS.md")
        }
        _ => Err(format!(
            "`mx install {}` is not supported yet (claude, codex, prime, pi, omp, freepi, freebuff, fx, jcode, opencode and unharnessed only)",
            crate::util::display_safe(&name.to_ascii_lowercase(), false)
        )),
    }
}

/// The plugin-aware entry `mx install` uses: a `tool` or `harness` plugin
/// named after the harness with an `install` hook runs it instead of the
/// built-in wiring. Any other kind is ignored, the way [`setup_for`](super::setup_for)
/// ignores it: a panel or a `cli` plugin has no business rewiring a harness.
pub fn install_for(root: &Path, cfg: &Config, harness: &str) -> Result<Vec<PathBuf>, String> {
    let plugin = cfg.plugins.get(harness).filter(|p| {
        p.enabled
            && matches!(
                p.kind,
                crate::plugin::Kind::Tool | crate::plugin::Kind::Harness
            )
            && p.hooks.install.is_some()
    });
    if let Some(plugin) = plugin {
        let argv = plugin.hooks.install.as_ref().expect("filtered above");
        // Inherit stdio so the user sees the hook's output, bounded by the 5 s
        // timeout so a wedged install hook cannot hang `mx install`.
        crate::worker::run_hook_inherit(argv, root).map_err(|e| {
            format!(
                "install hook `{}`: {}",
                display_safe(&argv[0], false),
                e
            )
        })?;
        return Ok(vec![]);
    }
    install_into_harness(root, harness)
}