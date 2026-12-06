//! `mx plugins list|validate|show`: the plugin registry surface.

use crate::{plugin, util};
use std::path::Path;

/// The usage of `mx plugins`, printed for an empty or unrecognised tail.
const PLUGINS_USAGE: &str = "usage: mx plugins list [--json] | validate <file> | show <name>";

/// `mx plugins list|validate|show`: the plugin registry surface.
///
/// Every option is validated here, the way the rest of the CLI does: `--json`
/// belongs to `list` alone, and a free argument or an unknown flag is a usage
/// error rather than a positional that happens to fit.
pub(super) fn plugin_cli(root: &Path, tail: &[String]) -> Result<i32, String> {
    let Some((verb, rest)) = tail.split_first() else {
        return Err(PLUGINS_USAGE.to_string());
    };
    match verb.as_str() {
        "list" => match rest {
            [] => plugin::list(root, false),
            [flag] if flag == "--json" => plugin::list(root, true),
            _ => Err(PLUGINS_USAGE.to_string()),
        },
        "validate" => match rest {
            [path] => {
                let p = plugin::validate(Path::new(path))?;
                // Both fields come from a manifest file, so they are terminal
                // text like any other config value.
                println!(
                    "ok: {} ({})",
                    util::display_safe(&p.name, false),
                    util::display_safe(p.kind.as_str(), false)
                );
                Ok(0)
            }
            _ => Err(PLUGINS_USAGE.to_string()),
        },
        "show" => match rest {
            [name] => plugin::show(root, name),
            _ => Err(PLUGINS_USAGE.to_string()),
        },
        _ => Err(PLUGINS_USAGE.to_string()),
    }
}