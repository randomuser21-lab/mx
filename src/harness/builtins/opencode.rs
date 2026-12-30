//! `OpenCode`: the launch spec and the driver.
//!
//! A worker is controlled through the mx CLI only and mx writes no
//! configuration for `OpenCode`. What lives here is the launch spec
//! (`--prompt`/`--session`, which keep the task out of the TUI composer), the
//! login check, and the `mx install` hook.
use std::path::PathBuf;

use crate::harness::ctx::{
    has_flag, is_command, HarnessCtx, HarnessDriver, LoginCheck, Saved, SpawnPlan,
};

use super::{Builtin, HarnessSpec};

const SPEC: HarnessSpec = HarnessSpec {
    name: "opencode",
    label: "OpenCode",
    command: "opencode",
    // OpenCode 2.4.2's TUI takes the first free argument as the directory
    // to start in, so the task rides in `--prompt` instead of being typed
    // into the composer. The driver adds `--session`: it creates the session
    // on the first launch and continues it on a restart (resume_args stays
    // empty).
    //
    // The TUI has no system-prompt flag, so the brief rides in the same
    // `--prompt` value, ahead of the task -- the free-pi precedent
    // (brief + task as user text, `worker/session.rs`) without typing
    // anything. It stays strictly per-worker (this session's argv, no
    // shared instructions file). When the brief is disabled it
    // expands empty and only the `Your first task:` label remains ahead
    // of the task (pinned in `harness::tests`).
    args: &["--prompt", "{brief}\n\nYour first task:\n{task}"],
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

/// Flags of a user's own `args` that already choose the session.
const SESSION_FLAGS: &[&str] = &["--session", "-s", "--continue", "-c"];

impl HarnessDriver for Driver {
    fn spawn_plan(&self, ctx: &HarnessCtx<'_>) -> Result<SpawnPlan, String> {
        if !is_command(ctx.command, SPEC.command) || has_flag(ctx.args, SESSION_FLAGS) {
            return Ok(SpawnPlan::default());
        }
        let id = if !ctx.conversation.is_empty() {
            // OpenCode keeps the sessions of every project in one store and
            // wants an id that starts with `ses`. The conversation id is what
            // a fresh start or a successor of the same name does not share.
            let key = crate::util::slugify(&crate::util::session_key(ctx.worker, ctx.root));
            format!("ses_{key}-{}", ctx.conversation)
        } else if ctx.resume {
            // The id an older mx gave to every worker.
            format!("ses_{}", ctx.session)
        } else {
            return Ok(SpawnPlan::default());
        };
        Ok(SpawnPlan {
            args: vec!["--session".to_string(), id],
        })
    }

    fn saved_conversation(&self, ctx: &HarnessCtx<'_>) -> Saved {
        if !is_command(ctx.command, SPEC.command) && !has_flag(ctx.args, SESSION_FLAGS) {
            Saved::No("its command is not `opencode` itself, so mx gives it no session flags")
        } else {
            Saved::Unknown
        }
    }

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
