//! `OpenCode`: the launch spec and the driver.
//!
//! mx registers no MCP server and writes no MCP configuration for `OpenCode`:
//! a worker is controlled through the CLI only. What remains here is the
//! launch spec (`--prompt`/`--session`, which keep the task out of the TUI
//! composer), the login check, and the `mx install` hook.
use std::path::{Path, PathBuf};

use crate::harness::ctx::{HarnessDriver, LoginCheck};
use crate::mcpconfig::install::install_result;

use super::{Builtin, HarnessSpec};

const SPEC: HarnessSpec = HarnessSpec {
    name: "opencode",
    label: "OpenCode",
    command: "opencode",
    // OpenCode 2.4.2's TUI takes the first free argument as the directory
    // to start in, so the task rides in `--prompt` instead of being typed
    // into the composer. `--session ses_<name>` creates the session on the
    // first launch and continues it on a restart: the id is stable per
    // worker, so a restart resumes the same conversation and re-sends the
    // task from these args (resume_args stays empty).
    //
    // The TUI has no system-prompt flag, so the brief rides in the same
    // `--prompt` value, ahead of the task -- the free-pi precedent
    // (brief + task as user text, `worker/session.rs`) without typing
    // anything. It stays strictly per-worker (this session's argv, no
    // shared instructions file) and, with `resume_args` empty, a restart
    // re-sends brief + task together. When the brief is disabled it
    // expands empty and only the `Your first task:` label remains ahead
    // of the task (pinned in `harness::tests`).
    args: &[
        "--prompt",
        "{brief}\n\nYour first task:\n{task}",
        "--session",
        "ses_{session}",
    ],
    prompt: "",
    // No system-prompt flag to fill: the brief is delivered through the
    // `{brief}` placeholder in `args` above, never through a file the
    // spawn writes (`brief_args` would also be skipped for an empty brief,
    // which the `--prompt` template cannot conditionalize away).
    brief_args: &[],
    resume_args: &[],
    // The bare `opencode` TUI has no --model flag; only `opencode run`
    // accepts it, and that subcommand exits after one answer. Empty
    // model_args makes `--model` a clean refusal instead of a pane that
    // dies at launch.
    model_args: &[],
    models: &[],
    models_command: &["opencode", "models"],
    models_json_key: "",
    models_column: 0,
    models_skip_lines: 0,
};

pub(crate) static BUILTIN: Builtin = Builtin {
    spec: &SPEC,
    aliases: &["open-code", "open_code"],
    driver: &Driver,
    wiring_path: None,
};

/// The project locations `OpenCode` loads configuration from. mx writes
/// neither of them any more, so this is a doctor probe surface only, kept
/// until the doctor wiring check goes away with the rest of the MCP support.
pub(crate) fn wiring_paths(root: &Path) -> (&'static str, Vec<PathBuf>) {
    (
        "project",
        vec![
            root.join("opencode.json"),
            root.join(OPENCODE_PROJECT_CONFIG),
        ],
    )
}

struct Driver;

impl HarnessDriver for Driver {
    fn install(&self, _name: &str, root: &Path) -> Result<Vec<PathBuf>, String> {
        // The project instruction block and nothing else: `OpenCode` gets no
        // server entry, so a worker exposes no mx tools.
        install_result(root, vec![], "AGENTS.md")
    }

    fn submit_presses(&self) -> u8 {
        // Unused: the task is delivered in argv, so no Enter is pressed.
        0
    }

    fn login_check(&self) -> Option<LoginCheck> {
        Some(LoginCheck {
            path: opencode_config_home().join("auth.json"),
            hint: "run `opencode auth login` and pick a provider",
        })
    }
}

/// `$XDG_CONFIG_HOME/opencode`, else `~/.config/opencode`.
///
/// The one directory `OpenCode` reads both `opencode.json` and `auth.json` from,
/// so the install path and the doctor login check cannot disagree.
pub(crate) fn opencode_config_home() -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| crate::util::home_dir().map(|home| home.join(".config")))
        .unwrap_or_else(|| PathBuf::from(".config"));
    base.join("opencode")
}

/// The project config `OpenCode` loads with the highest precedence.
const OPENCODE_PROJECT_CONFIG: &str = ".opencode/opencode.json";
