//! Unharnessed discovers `.unharnessed/settings.json` by walking up from the
//! directory it starts in. It gives a stdio MCP child a *minimal* environment
//! and forwards only the variables an entry references explicitly, with no
//! `:-` default, so identity is baked into argv (`--self`, `--parent`,
//! `--socket`) and the per-worker entry is written into the worker's own
//! working directory.
//!
//! Everything Unharnessed-specific lives here: the launch spec, the driver
//! (spawn plan, MCP wiring, `mx install`, login check), the per-worker session
//! directory and the doctor wiring path.
use std::path::{Path, PathBuf};

use crate::harness::ctx::{HarnessCtx, HarnessDriver, LoginCheck, SpawnPlan};
use crate::mcpconfig::capabilities::TOOL_TIMEOUT_SEC;
use crate::mcpconfig::common::{identity_args, merge_mcp_server};
use crate::mcpconfig::install::install_result;
use crate::mcpconfig::setup::McpSetup;
use crate::registry::Json;

use super::{Builtin, HarnessSpec};

const SPEC: HarnessSpec = HarnessSpec {
    name: "unharnessed",
    label: "Unharnessed",
    command: "unharnessed",
    args: &[],
    // `unharnessed "<prompt>"` starts an interactive session with a first
    // message, so the task rides in argv.
    prompt: "{task}",
    // The brief reaches the model through --append-system-prompt.
    brief_args: &["--append-system-prompt", "{brief}"],
    // A restart resumes this worker's own session directory (set by the
    // driver's spawn plan) with --continue.
    resume_args: &["--continue"],
    model_args: &["--model", "{model}"],
    models: &["cerebras/inkling-2-small"],
    // `unharnessed model list` prints a fixed-width table; the model name is
    // the second column, after the header.
    models_command: &["unharnessed", "model", "list"],
    models_json_key: "",
    models_column: 2,
    models_skip_lines: 1,
};

pub(crate) static BUILTIN: Builtin = Builtin {
    spec: &SPEC,
    aliases: &["un-harnessed", "un_harnessed"],
    driver: &Driver,
    wiring_path: Some(wiring_path),
};

/// Unharnessed's persistent wiring is the project `.unharnessed/settings.json`.
fn wiring_path(root: &Path) -> (&'static str, PathBuf) {
    ("project", root.join(".unharnessed").join("settings.json"))
}

/// Directory holding one worker's Unharnessed conversations, keyed by its tmux
/// session name. Unharnessed otherwise stores every conversation of a project in
/// one place, so `--continue` would resume whichever worker last wrote there.
pub(crate) fn unharnessed_session_dir(root: &Path, session: &str) -> PathBuf {
    crate::util::project_state_dir(root)
        .join("unharnessed")
        .join("sessions")
        .join(session)
}

struct Driver;

impl HarnessDriver for Driver {
    fn spawn_plan(&self, ctx: &HarnessCtx<'_>) -> Result<SpawnPlan, String> {
        // A dedicated session directory isolates this worker from its siblings,
        // and `--continue` then reloads only this worker's history.
        let dir = unharnessed_session_dir(ctx.root, ctx.session);
        crate::util::ensure_dir(&dir).map_err(|e| {
            format!(
                "cannot create Unharnessed session directory {}: {}",
                crate::util::display_safe(&dir.display().to_string(), false),
                crate::util::display_safe(&e.to_string(), false)
            )
        })?;
        Ok(SpawnPlan {
            args: vec!["--session-dir".to_string(), dir.display().to_string()],
        })
    }

    fn setup_mcp(&self, ctx: &HarnessCtx<'_>) -> Result<McpSetup, String> {
        let file = ctx.dir.join(".unharnessed").join("settings.json");
        let args = identity_args(ctx.root, ctx.worker, ctx.parent, ctx.socket);
        let entry = unharnessed_mcp_entry(&HarnessCtx::mx(), &args);
        let path = merge_mcp_server(&file, false, entry)?;
        Ok(McpSetup {
            args: vec![],
            files: vec![path],
        })
    }

    fn install(&self, _name: &str, root: &Path) -> Result<Vec<PathBuf>, String> {
        // Unharnessed reads project servers from `.unharnessed/settings.json`,
        // walking up from its start directory. No baked identity: a standalone
        // session has no worker, and `mx mcp` walks up to the nearest project.
        let file = root.join(".unharnessed").join("settings.json");
        let mx = crate::mcpconfig::mx_binary().display().to_string();
        let args = vec![
            "mcp".to_string(),
            "--root".to_string(),
            root.display().to_string(),
        ];
        let entry = unharnessed_mcp_entry(&mx, &args);
        let path = merge_mcp_server(&file, false, entry)?;
        install_result(root, vec![path], "AGENTS.md")
    }

    fn login_check(&self) -> Option<LoginCheck> {
        Some(LoginCheck {
            path: unharnessed_agent_dir().join("auth.json"),
            hint: "run `unharnessed` once and sign in with a provider",
        })
    }
}

/// `$UNHARNESSED_CODING_AGENT_DIR`, else `~/.unharnessed`.
pub(crate) fn unharnessed_agent_dir() -> PathBuf {
    std::env::var_os("UNHARNESSED_CODING_AGENT_DIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| crate::util::home_dir().map(|home| home.join(".unharnessed")))
        .unwrap_or_else(|| PathBuf::from(".unharnessed"))
}

/// Unharnessed's `mx` entry. Identity is baked into argv (`--self`,
/// `--parent`, `--socket`), exactly as Claude does.
///
/// The timeout is explicit (HA-05): Unharnessed's stdio server shape
/// carries an optional `callTimeoutMs` (milliseconds), and leaving it
/// out - as this entry used to - abandons the bound to the harness's
/// own default, which need not outlive the longest `wait_workers`
/// request `TOOL_TIMEOUT_SEC` is sized for, as Claude's per-worker
/// file sets explicitly. Unknown fields are ignored by its settings
/// parser, so the explicit value is safe on a version without the field.
pub(crate) fn unharnessed_mcp_entry(mx: &str, args: &[String]) -> Json {
    Json::Object(vec![
        ("type".into(), Json::String("stdio".into())),
        ("command".into(), Json::String(mx.to_string())),
        (
            "args".into(),
            Json::Array(args.iter().map(|a| Json::String(a.clone())).collect()),
        ),
        (
            "callTimeoutMs".into(),
            Json::Number((TOOL_TIMEOUT_SEC * 1000).to_string()),
        ),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unharnessed_entry_carries_an_explicit_call_timeout() {
        let entry = unharnessed_mcp_entry(
            "/opt/mx",
            &["mcp".to_string(), "--root".to_string(), "/proj".to_string()],
        );
        let fields = entry.as_object().expect("entry is an object");
        let get = |name: &str| fields.iter().find(|(k, _)| k == name).map(|(_, v)| v);
        assert_eq!(get("type").and_then(Json::as_str), Some("stdio"));
        assert_eq!(get("command").and_then(Json::as_str), Some("/opt/mx"));
        assert_eq!(
            get("callTimeoutMs").and_then(Json::as_u64),
            Some(TOOL_TIMEOUT_SEC * 1000),
            "the entry must bound calls explicitly, not inherit a default: {fields:?}"
        );
    }
}
