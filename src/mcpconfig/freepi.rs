//! free-pi reads project resources (`.pi/mcp.json`, extensions, settings) only
//! after the folder is trusted, and a worker inside tmux cannot answer the
//! trust prompt: the pane would sit on it forever. free-pi also rejects `-e`,
//! so the project MCP file is the whole wiring and the trust entry is written
//! on every launch.
use std::path::{Path, PathBuf};

use crate::harness::HarnessCtx;
use crate::registry::Json;
use crate::util::{atomic_write, display_safe};

use super::common::{json_pretty, lock_config, object_get_mut, read_or_empty};
use super::pi::write_pi_mcp_config;
use super::setup::McpSetup;

/// Where free-pi keeps its agent state. The CLI hardcodes the path next to its
/// own home, so mx must not invent one: `$HOME/.free-pi/agent` holds the MCP
/// server list, the settings and the project trust store.
pub(crate) fn freepi_agent_dir() -> PathBuf {
    crate::util::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".free-pi")
        .join("agent")
}

/// free-pi reads project resources (`.pi/mcp.json`, extensions, settings) only
/// after the folder is trusted, and a worker inside tmux cannot answer the
/// trust prompt: the pane would sit on it forever. Record the answer the user
/// would give when launching mx in their own checkout.
pub(crate) fn trust_freepi_project(root: &Path) -> Result<PathBuf, String> {
    trust_freepi_project_in(&freepi_agent_dir(), root)
}

/// The trust write, with the agent directory named explicitly so a test never
/// touches the real `$HOME`.
fn trust_freepi_project_in(agent_dir: &Path, root: &Path) -> Result<PathBuf, String> {
    let path = agent_dir.join("trust.json");
    let key = std::fs::canonicalize(root)
        .unwrap_or_else(|_| root.to_path_buf())
        .display()
        .to_string();
    // User-level trust store shared across projects: global lock.
    let _lock = lock_config(&path, true)?;
    let existing = read_or_empty(&path)?;
    let mut parsed = if existing.trim().is_empty() {
        Json::Object(Vec::new())
    } else {
        // The store is `{path: true|false|null}`. Anything else is a file mx
        // does not understand; leave it alone rather than replace it.
        Json::parse(&existing).map_err(|e| {
            format!(
                "{}: {}",
                display_safe(&path.display().to_string(), false),
                display_safe(&e, false)
            )
        })?
    };
    let entries = parsed.as_object_mut().ok_or_else(|| {
        format!(
            "{}: expected a JSON object",
            display_safe(&path.display().to_string(), false)
        )
    })?;
    if entries
        .iter()
        .any(|(k, v)| k == &key && v.as_bool() == Some(true))
    {
        return Ok(path);
    }
    match object_get_mut(entries, &key) {
        Some(slot) => *slot = Json::Bool(true),
        None => entries.push((key, Json::Bool(true))),
    }
    // free-pi writes this file sorted; match it so a later edit is a one-line
    // diff instead of a reshuffle.
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    if let Some(dir) = path.parent() {
        crate::util::ensure_dir(dir).map_err(|e| {
            format!(
                "cannot create {}: {}",
                display_safe(&dir.display().to_string(), false),
                display_safe(&e.to_string(), false)
            )
        })?;
    }
    let body = format!("{}\n", json_pretty(&parsed, 0));
    atomic_write(&path, &body).map_err(|e| {
        format!(
            "cannot write {}: {}",
            display_safe(&path.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })?;
    Ok(path)
}

/// free-pi's wiring. MCP is the whole integration: free-pi rejects `-e` and
/// `--append-system-prompt` before Pi's parser runs, so the extension Pi loads
/// is unavailable here, and the project MCP file is what carries the tools.
pub(crate) fn freepi_setup(ctx: &HarnessCtx) -> Result<McpSetup, String> {
    let file = write_pi_mcp_config(ctx.root, &ctx.mx())?;
    // Written on every launch: a user who declines once, or a fresh checkout
    // that never answered, must not leave every worker stuck at the prompt.
    let trust = trust_freepi_project(ctx.root)?;
    Ok(McpSetup {
        args: vec![],
        files: vec![file, trust],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn freepi_setup_uses_the_pi_project_file_without_an_extension() {
        // free-pi's own parser exits on `-e`, so the launch must add no
        // arguments at all; the project MCP file is the whole wiring.
        let root = crate::util::TempRoot::new("mcppfreepi");
        std::fs::create_dir_all(&root).unwrap();
        let agent_dir = root.join("agent");
        let mcp = write_pi_mcp_config(&root, "/opt/mx").unwrap();
        let trust = trust_freepi_project_in(&agent_dir, &root).unwrap();
        assert_eq!(mcp, root.join(super::super::pi::PI_MCP_FILE));
        assert_eq!(trust, agent_dir.join("trust.json"));
        let stored = std::fs::read_to_string(&trust).unwrap();
        let key = std::fs::canonicalize(&root).unwrap().display().to_string();
        assert!(stored.contains(&format!("\"{}\": true", key)), "{stored}");

        // A second spawn returns the same path and leaves the entry alone.
        let trust_again = trust_freepi_project_in(&agent_dir, &root).unwrap();
        assert_eq!(trust_again, trust);
        let stored_again = std::fs::read_to_string(&trust).unwrap();
        assert_eq!(stored, stored_again);
    }

    #[test]
    fn freepi_trust_keeps_other_projects_and_declined_entries() {
        let root = crate::util::TempRoot::new("mcpptrust");
        let agent_dir = root.join("agent");
        std::fs::create_dir_all(&agent_dir).unwrap();
        std::fs::write(
            agent_dir.join("trust.json"),
            "{\"/somewhere/else\": false, \"/third\": true}\n",
        )
        .unwrap();
        let project = root.join("project");
        std::fs::create_dir_all(&project).unwrap();
        let path = trust_freepi_project_in(&agent_dir, &project).unwrap();
        let parsed = Json::parse(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let entries = parsed.as_object().unwrap();
        assert!(entries
            .iter()
            .any(|(k, v)| k == "/third" && v.as_bool() == Some(true)));
        assert!(entries
            .iter()
            .any(|(k, v)| k == "/somewhere/else" && v.as_bool() == Some(false)));
        let added = std::fs::canonicalize(&project)
            .unwrap()
            .display()
            .to_string();
        assert!(entries
            .iter()
            .any(|(k, v)| k == &added && v.as_bool() == Some(true)));
    }
}
