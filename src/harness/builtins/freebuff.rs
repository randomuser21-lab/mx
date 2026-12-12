//! Freebuff (freebuff.com, formerly codebuff), verified against the CLI
//! 0.2.39 on linux x64.
//!
//! Every fact this integration relies on was proven on a real binary; the
//! command and its output are quoted next to it. What could not be proven is
//! left at the driver default and called out in "Not verified" below.
//!
//! * **No positional prompt.** `freebuff --help` documents exactly one
//!   positional argument, `command`, with the choices `login`, `doctor` and
//!   `/import`. `freebuff "please fix the build"` exits 1 with
//!   `error: command-argument value 'please fix the build' is invalid for
//!   argument 'command'. Allowed choices are login, doctor, /import.`, and two
//!   positionals give `error: too many arguments`. The task therefore goes in
//!   as keystrokes ([`TaskDelivery::Keys`]), the way free-pi's does.
//! * **Working directory.** `freebuff --help` lists `--cwd <directory>  Set the
//!   working directory (default: current directory)`, so the launch names the
//!   worker's directory explicitly instead of relying on the pane's cwd alone.
//! * **Resume.** `--continue [conversation-id]` is documented, and the TUI
//!   prints it itself when it opens: `To continue this session later, run:
//!   freebuff --continue <id>`.
//! * **No model flag.** `freebuff --version` prints `0.2.39` and `freebuff
//!   --help` lists `-v/--version`, `--continue`, `--cwd`, `--trust-agents` and
//!   `-h/--help` and nothing else; `grep -a -o "[ -~]\{0,60\}--model[ -~]\{0,60\}"
//!   ~/.config/manicode/freebuff` prints nothing. The TUI picks its model in
//!   the status line (`… · /model to change · …`). `model_args`, `models` and
//!   `models_command` stay empty, so `mx worker spawn --model` is refused for
//!   this harness instead of silently dropped.
//! * **No MCP wiring, and no `--trust-agents`.** mx supports no MCP server, so
//!   nothing writes `.agents/mcp.json` any more and the launch no longer needs
//!   `--trust-agents` ("Load this repository's .agents files and mcp.json
//!   without asking (for CI)"). Proven that the TUI still comes up without it:
//!   `script -qec "freebuff --cwd /tmp/fbprobe" /tmp/fbprobe/out.log` in a
//!   repository with no `.agents/` paints the banner, the model status line and
//!   the `Enter a coding task or / for commands` composer. (A repository whose
//!   own `.agents/mcp.json` already exists still asks for trust; that is the
//!   user's file, and freebuff's prompt for it is not something mx answers.)
//! * **Login marker** is `<config dir>/credentials.json`, where the config dir
//!   is `$FREEBUFF_CONFIG_DIR` when set and `~/.config/manicode` otherwise. It
//!   is the file `freebuff doctor` reads to report its `auth.signed-out`
//!   finding: `Not signed in — There is no saved sign-in on this computer.`
//!   (`ls ~/.config/manicode/credentials.json` exists on a signed-in machine.)
//!
//! Not verified, and left at the driver defaults rather than guessed: how many
//! Enter presses freebuff needs after its TUI paints (`submit_presses`, default
//! 2; free-pi needed 10 because it relaunches itself, freebuff 0.2.39 paints
//! once). A multi-line bracketed paste was pasted into the pane by hand and
//! kept both lines without submitting, so the default single paste
//! (`multiline_keys`) stands.
use std::path::{Path, PathBuf};

use crate::harness::ctx::{HarnessDriver, LoginCheck, TaskDelivery};
use crate::mcpconfig::install::install_result;

use super::{Builtin, HarnessSpec};

const SPEC: HarnessSpec = HarnessSpec {
    name: "freebuff",
    label: "Freebuff",
    command: "freebuff",
    // Documented by `freebuff --help`: `--cwd <directory>  Set the working
    // directory (default: current directory)`.
    args: &["--cwd", "{dir}"],
    // freebuff's parser rejects any positional that is not login/doctor//import,
    // so there is no prompt channel: the task is typed in (see the module doc).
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
    aliases: &["freebuff-cli"],
    driver: &Driver,
    wiring_path: None,
};

struct Driver;

impl HarnessDriver for Driver {
    fn install(&self, _name: &str, root: &Path) -> Result<Vec<PathBuf>, String> {
        // No harness config file to write: mx wires nothing into freebuff, and
        // freebuff reads `AGENTS.md` as project instructions by itself, so the
        // instructions block is the install.
        install_result(root, vec![], "AGENTS.md")
    }

    fn task_delivery(&self) -> TaskDelivery {
        // Proven above: a positional task is rejected by freebuff's own parser.
        TaskDelivery::Keys
    }

    fn needs_extended_keys(&self) -> bool {
        // Keys delivery: without extended keys a modified Enter is lost.
        true
    }

    fn login_check(&self) -> Option<LoginCheck> {
        Some(LoginCheck {
            path: freebuff_config_dir().join("credentials.json"),
            hint: "run `freebuff login` once, or start `freebuff` and sign in",
        })
    }
}

/// freebuff's config directory: `$FREEBUFF_CONFIG_DIR` when it is set, else
/// `~/.config/manicode`. The CLI hardcodes that fallback, so mx must not invent
/// its own path.
pub(crate) fn freebuff_config_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("FREEBUFF_CONFIG_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(dir);
    }
    crate::util::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".config")
        .join("manicode")
}
