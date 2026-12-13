//! Claude Code: the launch spec and the driver.
//!
//! A worker is controlled through the mx CLI only. What lives here is the
//! launch spec (`claude` argv, brief, model aliases) and the `mx install` hook,
//! which writes the project instruction block and nothing else.
use std::path::{Path, PathBuf};

use crate::config::instructions::install_result;
use crate::harness::ctx::HarnessDriver;

use super::{Builtin, HarnessSpec};

const SPEC: HarnessSpec = HarnessSpec {
    name: "claude",
    label: "Claude Code",
    command: "claude",
    args: &[],
    prompt: "{task}",
    brief_args: &["--append-system-prompt", "{brief}"],
    resume_args: &[],
    model_args: &["--model", "{model}"],
    // Claude's documented aliases, newest first. Documentary only: `claude`
    // is not installed on this machine, so these were not re-verified here.
    models: &["sonnet", "opus", "haiku"],
    models_command: &[],
    models_json_key: "",
    models_column: 0,
    models_skip_lines: 0,
};

pub(crate) static BUILTIN: Builtin = Builtin {
    spec: &SPEC,
    aliases: &[],
    driver: &Driver,
};

struct Driver;

impl HarnessDriver for Driver {
    fn install(&self, _name: &str, root: &Path) -> Result<Vec<PathBuf>, String> {
        // Claude Code reads CLAUDE.md as its project memory file.
        install_result(root, vec![], "CLAUDE.md")
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn install_claude_writes_the_instructions_block_only() {
        let root = crate::util::TempRoot::new("cl-install");
        crate::harness::install(&root, "claude").unwrap();
        assert!(root.join("CLAUDE.md").exists());
        let written: Vec<String> = std::fs::read_dir(root.path())
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name != "CLAUDE.md" && name != "CLAUDE.md.lock")
            .collect();
        assert!(
            written.is_empty(),
            "install must write nothing but the instructions block: {written:?}"
        );
    }
}
