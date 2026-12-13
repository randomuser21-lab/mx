//! Unharnessed: the launch spec and the driver.
//!
//! A worker is controlled through the mx CLI only and mx writes no
//! `.unharnessed/settings.json`. What lives here is the launch spec, the
//! per-worker session directory the spawn plan creates, the login check and the
//! `mx install` hook.
use std::path::{Path, PathBuf};

use crate::config::instructions::install_result;
use crate::harness::ctx::{HarnessCtx, HarnessDriver, LoginCheck, SpawnPlan};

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
    // Fallback only: shown when `models_command` below fails. These three ids
    // are what `unharnessed model list` really printed on this machine with
    // unharnessed 0.9.12+8ddbab9d2 (checked 2026-12-12); the live list is
    // always preferred when the command works.
    models: &["Qwen3.8-Flash-Next", "Qwen4-35B-A3B", "ovh:Qwen3.8-27B"],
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
};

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

    fn session_state_dir(&self, root: &Path, session: &str) -> Option<PathBuf> {
        // The directory the plan above creates, so `kill --forget` can drop it
        // and a successor reusing the session name cannot resume it.
        Some(unharnessed_session_dir(root, session))
    }

    fn install(&self, _name: &str, root: &Path) -> Result<Vec<PathBuf>, String> {
        // The project instruction block and nothing else.
        install_result(root, vec![], "AGENTS.md")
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
