//! Pi launches as a plain CLI: the brief rides in argv ahead of the task
//! (`brief_args`), the task itself is the positional `prompt`.
//!
//! A worker is controlled through the mx CLI only: there is no `.pi/` wiring to
//! write and no `-e` extension to load, and `mx install pi` writes nothing but
//! the project instructions block in `AGENTS.md`, which Pi reads on its own.
//!
//! Everything Pi-specific lives here: the launch spec and the `mx install`
//! driver.
use std::path::{Path, PathBuf};

use crate::config::instructions::install_result;
use crate::harness::ctx::HarnessDriver;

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
};

pub(crate) static BUILTIN: Builtin = Builtin {
    spec: &SPEC,
    aliases: &[],
    driver: &Driver,
};

struct Driver;

impl HarnessDriver for Driver {
    fn install(&self, _name: &str, root: &Path) -> Result<Vec<PathBuf>, String> {
        // No harness config file to write: Pi reads `AGENTS.md` as project
        // instructions by itself, so the instructions block is the install.
        install_result(root, vec![], "AGENTS.md")
    }
}
