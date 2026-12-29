//! `OpenCode`: the launch spec and the driver.
//!
//! A worker is controlled through the mx CLI only and mx writes no
//! configuration for `OpenCode`. What lives here is the launch spec
//! (`--prompt`/`--session`, which keep the task out of the TUI composer), the
//! login check, and the `mx install` hook.
use std::path::PathBuf;

use crate::harness::ctx::{HarnessDriver, LoginCheck};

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
    instructions_file: "AGENTS.md",
};

pub(crate) static BUILTIN: Builtin = Builtin {
    spec: &SPEC,
    aliases: &["open-code", "open_code"],
    driver: &Driver,
};

struct Driver;

impl HarnessDriver for Driver {
    fn submit_presses(&self) -> u8 {
        // Unused: the task is delivered in argv, so no Enter is pressed.
        0
    }

    fn login_check(&self) -> Option<LoginCheck> {
        // `auth.json` moved from the config home to the data home, and newer
        // versions may keep the login in their database. A file that is there
        // proves a login; no file proves nothing, so report no check rather
        // than a false "signed out".
        [opencode_data_home(), opencode_config_home()]
            .into_iter()
            .map(|dir| dir.join("auth.json"))
            .find(|path| path.is_file())
            .map(|path| LoginCheck {
                path,
                hint: "run `opencode auth login` and pick a provider",
            })
    }
}

/// `$XDG_DATA_HOME/opencode`, else `~/.local/share/opencode`: where `OpenCode`
/// keeps `auth.json`.
fn opencode_data_home() -> PathBuf {
    let base = std::env::var_os("XDG_DATA_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| crate::util::home_dir().map(|home| home.join(".local/share")))
        .unwrap_or_else(|| PathBuf::from(".local/share"));
    base.join("opencode")
}

/// `$XDG_CONFIG_HOME/opencode`, else `~/.config/opencode`: where older versions
/// kept `auth.json`. Only the login check reads either directory.
fn opencode_config_home() -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| crate::util::home_dir().map(|home| home.join(".config")))
        .unwrap_or_else(|| PathBuf::from(".config"));
    base.join("opencode")
}
