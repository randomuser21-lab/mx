//! Reading and validating one plugin manifest.
//!
//! [`parse_file`] turns a `plugin.toml` into a [`Plugin`]; [`validate`] adds
//! every rule a manifest must satisfy (name, schema, command, capabilities,
//! hooks, interval). [`load`] in the parent walks the tiers and calls
//! [`validate`] per directory, turning an error into a warning.

use crate::config;
use crate::util;
use std::fs;
use std::path::{Path, PathBuf};

use super::{
    display_path, Origin, Plugin, Kind, CAPS, PROTECTED_VERBS, SCHEMA_VERSION,
};

/// `~/.mx/plugins`, or `None` when the home directory is unknown.
///
/// A missing home is not an error: the global tier is simply skipped and the
/// project tier still loads.
pub fn global_plugins_dir() -> Option<PathBuf> {
    util::home_dir().map(|h| h.join(".mx").join("plugins"))
}

/// Read one manifest.
///
/// The returned plugin carries `path` and `origin`; every other field comes
/// from [`config::parse_plugin`], which parses the TOML subset and leaves
/// `path` empty and `origin` a placeholder that `parse_file` overwrites.
pub fn parse_file(path: &Path, origin: Origin) -> Result<Plugin, String> {
    let content = fs::read_to_string(path)
        .map_err(|e| format!("{}: {}", display_path(path), e))?;
    let mut plugin = config::parse_plugin(&content)?;
    plugin.path = path.to_path_buf();
    plugin.origin = origin;
    Ok(plugin)
}

/// Parse `path` and check every rule a manifest must satisfy.
///
/// The directory holding `plugin.toml` is the plugin's name: a manifest that
/// declares a different `name` is refused, and one that declares none takes the
/// directory name. A manifest that breaks a rule is an error here; [`load`]
/// turns that error into a warning so one bad plugin cannot block the boot.
///
/// [`load`]: super::load
pub fn validate(path: &Path) -> Result<Plugin, String> {
    let mut plugin = parse_file(path, Origin::Project)?;
    let dir = path
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .ok_or_else(|| format!("plugin manifest `{}` has no directory name", display_path(path)))?;
    let shown = util::display_safe(dir, false);
    if !plugin.name.is_empty() && plugin.name != dir {
        return Err(format!(
            "plugin `{}` declares name `{}`, expected `{}`",
            shown,
            util::display_safe(&plugin.name, false),
            shown
        ));
    }
    plugin.name = dir.to_string();
    // A manifest written for a newer schema is refused rather than read with
    // defaults that may mean something else: the file is the plugin's whole
    // contract, so guessing is worse than a clear error.
    if plugin.schema_version > SCHEMA_VERSION {
        return Err(format!(
            "plugin `{}` uses schema_version {}, this mx reads {}",
            shown, plugin.schema_version, SCHEMA_VERSION
        ));
    }
    if !is_slug(dir) {
        return Err(format!(
            "plugin `{}` is not a valid name: use 1-32 lowercase letters, digits or dashes",
            shown
        ));
    }
    // A plugin named after a core verb would shadow it in the catch-all, so the
    // name itself is refused here rather than at the call site.
    if PROTECTED_VERBS.contains(&plugin.name.as_str()) {
        return Err(format!(
            "plugin `{}` is named after a core verb that cannot be replaced",
            shown
        ));
    }
    // A `hook` plugin adds hooks without a verb, and a `tool` plugin may only
    // carry wiring/install hooks, so neither needs a `command`. Every other
    // kind is run as a command and must carry one.
    if plugin.kind != Kind::Hook
        && !(plugin.kind == Kind::Tool
            && plugin.hooks.iter().any(|(_, argv)| argv.is_some()))
    {
        if plugin.command.is_empty() {
            return Err(format!("plugin `{}` has no command", shown));
        }
        if plugin.command[0].trim().is_empty() {
            return Err(format!("plugin `{}` has an empty command[0]", shown));
        }
    }
    if plugin.kind == Kind::Hook && !plugin.command.is_empty() && plugin.command[0].trim().is_empty() {
        return Err(format!("plugin `{}` has an empty command[0]", shown));
    }
    // A hook with an empty argv parses to `Some(vec![])` and would panic at
    // `argv[0]` when it runs; reject it here, the same way `command` is checked.
    for (label, argv) in plugin.hooks.iter() {
        if let Some(argv) = argv {
            if argv.is_empty() || argv[0].trim().is_empty() {
                return Err(format!(
                    "plugin `{}` has an empty [{}] argv",
                    shown, label
                ));
            }
        }
    }
    for cap in &plugin.requires {
        if !CAPS.contains(&cap.as_str()) {
            return Err(format!(
                "plugin `{}` requires unknown capability `{}` (known: {})",
                shown,
                util::display_safe(cap, false),
                CAPS.join(", ")
            ));
        }
    }
    // A `hook` plugin with a command is dispatched as a verb; one without a
    // command needs at least one hook to be useful.
    if plugin.kind == Kind::Hook
        && plugin.command.is_empty()
        && plugin.hooks.iter().all(|(_, argv)| argv.is_none())
    {
        return Err(format!("plugin `{}` is a hook but declares no hook", shown));
    }
    if plugin.kind == Kind::Harness && plugin.description.trim().is_empty() {
        return Err(format!(
            "plugin `{}` is a harness but has an empty description",
            shown
        ));
    }
    // `mcp` selects the base wiring; an unknown value would silently fall back
    // to the built-in setup, so refuse it here.
    if let Some(mcp) = &plugin.mcp {
        if !matches!(mcp.as_str(), "claude" | "codex" | "none") {
            return Err(format!(
                "plugin `{}` has unknown mcp `{}` (known: claude, codex, none)",
                shown,
                util::display_safe(mcp, false)
            ));
        }
    }
    if plugin.kind == Kind::Panel && !(1..=3600).contains(&plugin.interval) {
        return Err(format!(
            "plugin `{}` is a panel but declares interval {} (expected 1..=3600)",
            shown, plugin.interval
        ));
    }
    Ok(plugin)
}

/// Whether `have` satisfies an `engines` requirement.
///
/// `engines` is `MAJOR.MINOR`; `have` may carry a build suffix
/// (`0.1.0+218.742a5076`), so only the leading number of each dot-separated
/// component is read. Comparison is lexicographic on `(major, minor, patch)`,
/// a missing component counting as 0. A version with no leading number on
/// either side answers `true`: refusing to boot over an unreadable string is
/// worse than running a plugin that might not fit.
pub fn version_at_least(engines: &str, have: &str) -> bool {
    match (util::parse_version(engines), util::parse_version(have)) {
        (Some(want), Some(have)) => have >= want,
        _ => true,
    }
}

/// `^[a-z0-9][a-z0-9-]{0,31}$`.
fn is_slug(s: &str) -> bool {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) if c.is_ascii_lowercase() || c.is_ascii_digit() => {}
        _ => return false,
    }
    s.len() <= 32 && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}