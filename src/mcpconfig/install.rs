//! `mx install <harness>`: write the integration into the harness's own
//! configuration so `mx` is available without launching through mx. The
//! per-harness body is the driver's `install` (see
//! `crate::harness::builtins`); this module is the entry point and the shared
//! instructions-file tail.
use std::path::{Path, PathBuf};

use super::capabilities::write_instructions;

/// Write the integration into the harness's own configuration, so `mx` is
/// available there without launching through mx.
pub(crate) fn install_into_harness(root: &Path, harness: &str) -> Result<Vec<PathBuf>, String> {
    let builtin = crate::harness::from_name(harness);
    builtin.driver.install(harness, root)
}

/// The shared tail of every driver's `install`: append the project instructions
/// file (`AGENTS.md`, or `CLAUDE.md` for Claude Code) to the files a driver
/// already produced and wrap the list for return.
pub(crate) fn install_result(
    root: &Path,
    mut files: Vec<PathBuf>,
    instructions: &str,
) -> Result<Vec<PathBuf>, String> {
    files.push(write_instructions(root, instructions)?);
    Ok(files)
}
