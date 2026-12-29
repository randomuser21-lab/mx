//! tmux socket resolution: explicit flag, config, environment, then a
//! per-project hashed socket name.

use crate::config::Config;
use std::path::Path;

#[must_use]
pub(crate) fn socket_for(cfg: &Config, root: &Path, explicit: Option<String>) -> String {
    if let Some(socket) = explicit {
        return socket;
    }
    if !cfg.general.socket.trim().is_empty() {
        return cfg.general.socket.clone();
    }
    // The variable keeps nested calls on their parent's server. With `--root`
    // on another project it names the wrong one: `kill NAME` there would close
    // this project's `NAME`.
    if crate::util::env_describes_project(root) {
        if let Ok(socket) = std::env::var("MX_TMUX_SOCKET") {
            if !socket.trim().is_empty() {
                return socket;
            }
        }
    }
    project_socket(root)
}

/// One tmux server per project. Two projects can then both have a `tests`
/// worker without their sessions colliding on `mx-tests`.
pub(super) fn project_socket(root: &Path) -> String {
    let canonical = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let hash = crate::util::fnv1a(&canonical.display().to_string());
    let name = canonical.file_name().map_or_else(
        || "project".to_string(),
        |n| crate::util::truncate_slug(&n.to_string_lossy(), 20),
    );
    // The project folder may already be named mx-something; avoid mx-mx-.
    let name = name.trim_start_matches("mx-").to_string();
    format!("mx-{}-{:08x}", name, hash as u32)
}

/// Whether `socket` has the shape [`project_socket`] builds, for any project.
pub(crate) fn is_project_socket(socket: &str) -> bool {
    socket
        .strip_prefix("mx-")
        .and_then(|rest| rest.rsplit_once('-'))
        .is_some_and(|(_, hash)| hash.len() == 8 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
}
