//! The read-only path `mx doctor` probes to decide whether a harness is wired,
//! without creating or writing anything.
use std::path::{Path, PathBuf};

use super::pi::PI_MCP_FILE;

/// Where a harness's mx MCP wiring lives, for `mx doctor`. Read-only: returns
/// the path the matching `*_setup` would touch, without creating or writing
/// anything. `None` = wiring is per-worker / launch-arg / profile based, so
/// there is no single project or user file whose presence means "wired".
pub(crate) fn mcp_wiring_path(
    root: &Path,
    kind: crate::harness::HarnessKind,
) -> Option<(&'static str, PathBuf)> {
    use crate::harness::HarnessKind::*;
    Some(match kind {
        // Per-worker file under the state dir, passed with --mcp-config.
        Claude | Codex | Custom => return None,
        // `mx install` writes the project file a plain session loads, so that
        // is the path doctor probes (not the per-worker `.opencode` file).
        Opencode => ("project", root.join("opencode.json")),
        Unharnessed => ("project", root.join(".unharnessed").join("settings.json")),
        // Project files, relative to the project root.
        Pi | Freepi => ("project", root.join(PI_MCP_FILE)),
        // Primary copy only; the private fallback in the state dir
        // (<state>/omp/mx-omp.ts) is deliberately not probed.
        Omp => (
            "project",
            root.join(".omp").join("extensions").join("mx-omp.ts"),
        ),
    })
}
