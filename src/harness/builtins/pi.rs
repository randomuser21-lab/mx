//! Pi launches as a plain CLI: the brief rides in argv ahead of the task
//! (`brief_args`), the task itself is the positional `prompt`.
//!
//! A worker is controlled through the mx CLI only: there is no `.pi/` wiring to
//! write and no `-e` extension to load, and `mx install pi` writes nothing but
//! the project instructions block in `AGENTS.md`, which Pi reads on its own.
//!
//! Everything Pi-specific lives here: the launch spec and the driver, which
//! gives each conversation a folder of its own.
use std::path::{Path, PathBuf};

use crate::harness::ctx::{has_flag, is_command, HarnessCtx, HarnessDriver, Saved, SpawnPlan};
use crate::util::display_safe;

use super::{Builtin, HarnessSpec};

const SPEC: HarnessSpec = HarnessSpec {
    name: "pi",
    label: "Pi",
    command: "pi",
    args: &[],
    prompt: "{task}",
    brief_args: &["--append-system-prompt", "{brief}"],
    resume_args: &[],
    // pi 1.7.0 documents `--model <pattern>` (provider/id, globs, fuzzy)
    // and parses it before it validates the value, so the flag is real.
    model_args: &["--model", "{model}"],
    models: &[],
    // `pi --list-models` prints the same fixed-width table as unharnessed:
    // `provider  model  context  max-out  thinking  images` plus one header
    // row, so the model id is column 2 after one skipped line.
    models_command: &["pi", "--list-models"],
    models_json_key: "",
    models_column: 2,
    models_skip_lines: 1,
    instructions_file: "AGENTS.md",
};

pub(crate) static BUILTIN: Builtin = Builtin {
    spec: &SPEC,
    aliases: &[],
    driver: &Driver,
};

struct Driver;

/// Flags of a user's own `args` that already choose the conversation or where
/// it is stored.
const SESSION_FLAGS: &[&str] = &[
    "--session-dir",
    "--session-id",
    "--session",
    "--continue",
    "-c",
    "--resume",
    "-r",
    "--fork",
    "--no-session",
];

/// The folder of one conversation. The id is part of it because Pi saves
/// nothing before the first exchange: a `--fresh` start cut before that must
/// not make the next restart continue the conversation it left.
fn conversation_dir(ctx: &HarnessCtx<'_>) -> PathBuf {
    pi_session_dir(ctx.root, ctx.session).join(ctx.conversation)
}

/// Directory holding every conversation of one worker, keyed by its tmux
/// session name.
fn pi_session_dir(root: &Path, session: &str) -> PathBuf {
    crate::util::project_state_dir(root)
        .join("pi")
        .join("sessions")
        .join(session)
}

impl HarnessDriver for Driver {
    /// `--session-dir` and not `--session-id`: Pi has the first since 0.30.0 and
    /// the second since 0.76.0 only, and exits on an option it does not know.
    fn spawn_plan(&self, ctx: &HarnessCtx<'_>) -> Result<SpawnPlan, String> {
        if ctx.conversation.is_empty()
            || !is_command(ctx.command, SPEC.command)
            || has_flag(ctx.args, SESSION_FLAGS)
        {
            return Ok(SpawnPlan::default());
        }
        let dir = conversation_dir(ctx);
        crate::util::ensure_dir(&dir).map_err(|e| {
            format!(
                "cannot create Pi session directory {}: {}",
                display_safe(&dir.display().to_string(), false),
                display_safe(&e.to_string(), false)
            )
        })?;
        let mut args = vec!["--session-dir".to_string(), dir.display().to_string()];
        if ctx.resume {
            args.push("--continue".to_string());
        }
        Ok(SpawnPlan { args })
    }

    fn saved_conversation(&self, ctx: &HarnessCtx<'_>) -> Saved {
        if has_flag(ctx.args, SESSION_FLAGS) {
            Saved::No("its configured args choose the conversation")
        } else if !is_command(ctx.command, SPEC.command) {
            Saved::No("its command is not `pi` itself, so mx gives it no session flags")
        } else if ctx.conversation.is_empty() {
            Saved::No("it was started by an mx that did not record its conversation")
        } else if holds_a_session(&conversation_dir(ctx)) {
            Saved::Yes
        } else {
            // `--continue` would start an empty conversation, without the task.
            Saved::No("Pi has no saved conversation for it")
        }
    }

    fn session_state_dir(&self, root: &Path, session: &str) -> Option<PathBuf> {
        Some(pi_session_dir(root, session))
    }
}

/// Pi writes one `<time>_<id>.jsonl` for each session, right in the folder.
fn holds_a_session(dir: &Path) -> bool {
    std::fs::read_dir(dir).is_ok_and(|entries| {
        entries
            .flatten()
            .any(|entry| entry.path().extension().is_some_and(|x| x == "jsonl"))
    })
}
