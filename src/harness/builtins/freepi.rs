//! free-pi is `npx free-pi-cli@latest`, a CLI with its own argv parser that
//! refuses anything but its documented flags, so mx types the task into its TUI
//! after the pane paints (`TaskDelivery::Keys`).
//!
//! mx has no MCP support: there is no `.pi/mcp.json` to merge, no project trust
//! entry to write for one, and `wiring_path` is `None`. `mx install freepi`
//! writes only the project instructions block in `AGENTS.md`.
//!
//! Everything free-pi-specific lives here: the launch spec and the driver (task
//! delivery, `mx install`, login check).
use std::path::PathBuf;

use crate::harness::ctx::{HarnessDriver, LoginCheck, TaskDelivery};
use crate::mcpconfig::install::install_result;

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
    wiring_path: None,
};

struct Driver;

impl HarnessDriver for Driver {
    fn install(&self, _name: &str, root: &std::path::Path) -> Result<Vec<PathBuf>, String> {
        // free-pi refuses `-e` and mx wires nothing into it, so the project
        // instructions block is the whole install.
        install_result(root, vec![], "AGENTS.md")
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
        // composer. A single-line payload skips the bracketed paste entirely
        // (a task too long for one `send-keys` is pasted through a tmux buffer
        // without the markers, which is literal text, not a paste).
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
/// own home, so mx must not invent one: `$HOME/.free-pi/agent` holds the
/// credentials this harness reports on.
pub(crate) fn freepi_agent_dir() -> PathBuf {
    crate::util::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".free-pi")
        .join("agent")
}
