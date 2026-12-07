//! free-pi reads project resources (`.pi/mcp.json`, extensions, settings) only
//! after the folder is trusted, and a worker inside tmux cannot answer the
//! trust prompt: the pane would sit on it forever. free-pi also rejects `-e`,
//! so the project MCP file is the whole wiring and the trust entry is written
//! on every launch.
//!
//! Everything free-pi-specific lives here: the launch spec, the driver (MCP
//! wiring, task delivery, `mx install`, login check) and the doctor wiring path.
use std::path::{Path, PathBuf};

use crate::harness::builtins::pi::write_pi_mcp_config;
use crate::harness::ctx::{HarnessCtx, HarnessDriver, LoginCheck, TaskDelivery};
use crate::mcpconfig::common::{json_pretty, lock_config, object_get_mut, read_or_empty};
use crate::mcpconfig::install::install_result;
use crate::mcpconfig::setup::McpSetup;
use crate::registry::Json;
use crate::util::{atomic_write, display_safe};

use super::{Builtin, HarnessSpec};

const SPEC: HarnessSpec = HarnessSpec {
    name: "freepi",
    label: "free-pi",
    // npx keeps the harness on the published CLI, which is what the user asked
    // for; the pinned `--continue` resume flag is the one free-pi itself
    // documents.
    command: "npx",
    args: &["-y", "free-pi-cli@latest"],
    // free-pi's own parser refuses a positional prompt, so mx types the task
    // into its TUI after the pane paints.
    prompt: "",
    brief_args: &[],
    resume_args: &["--continue"],
    model_args: &[],
    models: &[],
    models_command: &[],
    models_json_key: "",
    models_column: 0,
    models_skip_lines: 0,
};

pub(crate) static BUILTIN: Builtin = Builtin {
    spec: &SPEC,
    aliases: &["free-pi", "free_pi"],
    driver: &Driver,
    wiring_path,
};

/// free-pi's persistent wiring is the project `.pi/mcp.json`.
// The `Option` is the contract: `claude` and `codex` return `None` for the
// same fn-pointer shape, so this harness's always-present wiring keeps the
// signature instead of specializing one member of the table.
#[allow(clippy::unnecessary_wraps)]
fn wiring_path(root: &Path) -> Option<(&'static str, PathBuf)> {
    Some(("project", root.join(super::pi::PI_MCP_FILE)))
}

struct Driver;

impl HarnessDriver for Driver {
    fn setup_mcp(&self, ctx: &HarnessCtx) -> Result<McpSetup, String> {
        let file = write_pi_mcp_config(ctx.root, &ctx.mx())?;
        // Written on every launch: a user who declines once, or a fresh checkout
        // that never answered, must not leave every worker stuck at the prompt.
        let trust = trust_freepi_project(ctx.root)?;
        Ok(McpSetup {
            args: vec![],
            files: vec![file, trust],
        })
    }

    fn install(&self, _name: &str, root: &Path) -> Result<Vec<PathBuf>, String> {
        // free-pi refuses `-e`, so there is no extension to install. The
        // project MCP file is the whole wiring, plus the trust entry
        // without which free-pi ignores that file after asking.
        let mx = crate::mcpconfig::mx_binary().display().to_string();
        let mcp_file = write_pi_mcp_config(root, &mx)?;
        let trust = trust_freepi_project(root)?;
        install_result(root, vec![mcp_file, trust], "AGENTS.md")
    }

    fn needs_extended_keys(&self) -> bool {
        true
    }

    fn task_delivery(&self) -> TaskDelivery {
        // free-pi's own argv parser treats anything but its documented flags as
        // an unknown argument and exits, so Pi's positional prompt (and
        // `--append-system-prompt`, and `-e`) never reach Pi.
        TaskDelivery::Keys
    }

    fn multiline_keys(&self) -> bool {
        // free-pi's editor buffers every key after a bracketed-paste start until
        // it sees the end marker, and the paste tmux sends here never delivers
        // one: the editor then swallows the Enter and the task stays in the
        // composer. A single-line payload skips the paste path entirely.
        false
    }

    fn submit_presses(&self) -> u8 {
        // Measured on free-pi 0.6.25: the first Enter that lands after the TUI
        // paints is dropped (free-pi relaunches itself, and input reaching the
        // previous process goes nowhere), and submission arrived around seven
        // seconds after the spawn. Ten presses at 1.1 s cover that window with
        // margin; every one after the successful submit is a no-op.
        10
    }

    fn login_check(&self) -> Option<LoginCheck> {
        Some(LoginCheck {
            path: freepi_agent_dir().join("credentials.json"),
            hint: "run `npx free-pi-cli@latest` once and sign in with GitHub",
        })
    }
}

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn freepi_setup_uses_the_pi_project_file_without_an_extension() {
        let root = crate::util::TempRoot::new("mcppfreepi");
        std::fs::create_dir_all(&root).unwrap();
        let agent_dir = root.join("agent");
        let mcp = write_pi_mcp_config(&root, "/opt/mx").unwrap();
        let trust = trust_freepi_project_in(&agent_dir, &root).unwrap();
        assert_eq!(mcp, root.join(super::super::pi::PI_MCP_FILE));
        assert_eq!(trust, agent_dir.join("trust.json"));
        let stored = std::fs::read_to_string(&trust).unwrap();
        let key = std::fs::canonicalize(&root).unwrap().display().to_string();
        assert!(stored.contains(&format!("\"{key}\": true")), "{stored}");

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
