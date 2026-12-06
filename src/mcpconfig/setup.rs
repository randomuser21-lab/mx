//! The single dispatch point that turns a harness name into an [`McpSetup`],
//! plus the plugin-aware `setup_for` that lets a `tool`/`harness` plugin with
//! an `mcp` hook take over the base wiring.
use std::path::{Path, PathBuf};

use crate::config::Config;
use crate::util::display_safe;

use super::claude::claude_setup;
use super::codex::codex_setup;

pub struct McpSetup {
    pub args: Vec<String>,
    pub files: Vec<PathBuf>,
}

/// Prepare the MCP wiring for one worker session of `harness`.
///
/// `worker` is the session's own name; `parent` is the worker that spawned it.
/// They must stay distinct: `message_parent` targets the parent, `spawn_worker`
/// records this worker as the parent of its children.
///
/// `dir` is the worker's working directory. It is kept for harnesses that
/// resolve configuration relative to where they start. `socket` is the tmux
/// socket the worker lives on; harnesses that do not document environment
/// inheritance get it in argv so nested calls cannot drift to another server.
pub fn setup_in(
    root: &Path,
    harness: &str,
    worker: &str,
    parent: &str,
    dir: &Path,
    socket: &str,
    policy: &crate::policy::ToolPolicy,
) -> Result<McpSetup, String> {
    // One dispatch point. A harness mx does not know gets the empty default
    // rather than a guessed integration.
    crate::harness::HarnessKind::from_name(harness)
        .driver()
        .setup_mcp(&crate::harness::HarnessCtx::new(
            root, worker, parent, dir, socket, policy,
        ))
}

/// Prepare the MCP wiring for one worker of `harness`, honouring a plugin of
/// that name.
///
/// A plugin of kind `tool` or `harness` named `harness` with an `mcp` hook
/// takes over: the manifest `mcp` key selects the base wiring (`claude`,
/// `codex`, or the built-in `setup_in` for `none`/absent), then the hook argv
/// runs with the worker context on stdin. Without such a plugin this is
/// `setup_in` unchanged.
#[allow(clippy::too_many_arguments)] // distinct worker-context params; grouping would be artificial
pub fn setup_for(
    root: &Path,
    cfg: &Config,
    harness: &str,
    worker: &str,
    parent: &str,
    dir: &Path,
    socket: &str,
    policy: &crate::policy::ToolPolicy,
) -> Result<McpSetup, String> {
    let plugin = cfg.plugins.get(harness).filter(|p| {
        p.enabled
            && matches!(
                p.kind,
                crate::plugin::Kind::Tool | crate::plugin::Kind::Harness
            )
            && p.hooks.mcp.is_some()
    });
    let Some(plugin) = plugin else {
        return setup_in(root, harness, worker, parent, dir, socket, policy);
    };
    let ctx = crate::harness::HarnessCtx::new(root, worker, parent, dir, socket, policy);
    let base = match plugin.mcp.as_deref() {
        Some("claude") => claude_setup(&ctx)?,
        Some("codex") => codex_setup(&ctx)?,
        // `validate` rejects any other value; `none`/absent is the built-in.
        Some("none") | None => setup_in(root, harness, worker, parent, dir, socket, policy)?,
        Some(other) => {
            return Err(format!(
                "plugin `{}` has unknown mcp `{}` (known: claude, codex, none)",
                plugin.name,
                display_safe(other, false)
            ))
        }
    };
    let argv = plugin.hooks.mcp.as_ref().expect("filtered above");
    let shown = display_safe(&argv[0], false);
    let request = crate::worker::hook_request("mcp", &ctx);
    let hook_args = match crate::worker::run_hook_line(argv, &request, root) {
        Ok((Some(0), line)) => crate::worker::parse_hook_args(line.trim(), "mcp", &argv[0]),
        Ok((code, _)) => {
            remove_base_wiring(&base);
            return Err(format!(
                "mcp hook `{}` exited with {}",
                shown,
                code.map(|c| c.to_string())
                    .unwrap_or_else(|| "no code".into())
            ));
        }
        Err(e) => {
            remove_base_wiring(&base);
            return Err(format!("mcp hook `{}`: {}", shown, e));
        }
    };
    let hook_args = match hook_args {
        Ok(args) => args,
        Err(e) => {
            // The base wiring was already written: a hook that refuses must not
            // leave an orphan config file behind.
            remove_base_wiring(&base);
            return Err(e);
        }
    };
    let mut base = base;
    base.args.extend(hook_args);
    Ok(base)
}

/// Remove the files a base wiring wrote, so a hook that refuses leaves nothing
/// behind. Best-effort: a missing file is not an error. `files` covers the
/// `setup_in` bases (prime/pi/omp/…); `--mcp-config=` covers claude/codex.
fn remove_base_wiring(setup: &McpSetup) {
    for file in &setup.files {
        let _ = std::fs::remove_file(file);
    }
    for arg in &setup.args {
        if let Some(path) = arg.strip_prefix("--mcp-config=") {
            let _ = std::fs::remove_file(path);
        }
    }
}