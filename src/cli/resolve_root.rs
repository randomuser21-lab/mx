//! Turn an optional explicit root into a resolved project root: explicit path,
//! `MX_PROJECT`, then a walk up to the nearest project marker.
//!
//! A marker identifies the *root*; it does not say which config file
//! is in effect. In the shipped global state mode the project config
//! lives in the global per-project store, so a `<root>/.mx` (or its
//! `config.toml`) found here is only a marker — `Config::load` warns
//! when such a local file exists but will be ignored (CF-01).

use crate::util;
use std::env;
use std::path::PathBuf;

pub(super) fn resolve_root(explicit: Option<&str>) -> Result<PathBuf, String> {
    let start = match explicit {
        Some(p) => PathBuf::from(p),
        None => env::current_dir().map_err(|e| format!("cannot read current directory: {e}"))?,
    };
    let start = start.canonicalize().map_err(|e| {
        format!(
            "cannot access {}: {}",
            util::display_safe(&start.display().to_string(), false),
            util::display_safe(&e.to_string(), false)
        )
    })?;
    if explicit.is_none() {
        // MX_PROJECT is the project that owns this agent session. It must win
        // over cwd: a harness may run a command from a subdirectory or from
        // outside the tree, and children must stay in the same orchestration.
        if let Ok(project) = env::var("MX_PROJECT") {
            if !project.trim().is_empty() {
                let path = PathBuf::from(project.trim());
                return path.canonicalize().map_err(|e| {
                    format!(
                        "invalid MX_PROJECT `{}`: {}",
                        util::display_safe(&path.display().to_string(), false),
                        util::display_safe(&e.to_string(), false)
                    )
                });
            }
        }
    }
    // Walk up to the nearest project marker when no explicit root is given.
    // `.mx/config.toml` is listed explicitly for readability even
    // though `.mx` alone already matches it: both are root markers,
    // not (in global mode) the loaded config path.
    if explicit.is_none() {
        let mut cur = Some(start.as_path());
        while let Some(dir) = cur {
            if dir.join(".mx/config.toml").exists()
                || dir.join(".git").exists()
                || dir.join(".mx").exists()
            {
                return Ok(dir.to_path_buf());
            }
            cur = dir.parent();
        }
    }
    Ok(start)
}
