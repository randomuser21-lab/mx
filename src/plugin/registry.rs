//! The on-disk lookup and the `list`/`show` surfaces.
//!
//! [`load`] walks the global then project tier and builds a [`Registry`];
//! [`list`] and [`show`] render it for `mx plugins`.

use crate::util;
use std::fs;
use std::path::{Path, PathBuf};

use super::{
    display_path, global_plugins_dir, validate, version_at_least, Origin, Plugin, Registry,
};

/// Load every plugin of `root`.
///
/// The global tier (`~/.mx/plugins`) is read first, then the project tier
/// (`<root>/.mx/plugins`); within a tier, directories are visited in
/// alphabetical order so the result does not depend on the file system. A
/// missing tier, a missing `plugin.toml`, or a manifest that fails
/// [`validate`] is skipped with a warning; a duplicate name inside one tier is
/// an error; a project plugin replaces a global one of the same name.
pub fn load(root: &Path) -> Result<Registry, String> {
    let mut registry = Registry::default();
    for origin in [Origin::Global, Origin::Project] {
        let dir = match origin {
            Origin::Global => match global_plugins_dir() {
                Some(dir) => dir,
                None => continue,
            },
            _ => root.join(".mx").join("plugins"),
        };
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(_) => continue,
        };
        let mut dirs: Vec<PathBuf> = entries
            .flatten()
            .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
            .map(|e| e.path())
            .collect();
        dirs.sort_by(|a, b| a.file_name().cmp(&b.file_name()));
        for plugin_dir in dirs {
            let manifest = plugin_dir.join("plugin.toml");
            if !manifest.exists() {
                continue;
            }
            let mut plugin = match validate(&manifest) {
                Ok(plugin) => plugin,
                Err(e) => {
                    // Keep the reason both as a boot warning and as an invalid
                    // row, so `mx plugins list` can surface it (PLG-12).
                    let name = plugin_dir
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("")
                        .to_string();
                    registry.warnings.push(e.clone());
                    registry.invalid.push(super::InvalidPlugin {
                        name,
                        origin,
                        reason: e,
                    });
                    continue;
                }
            };
            plugin.origin = origin;
            // `validate` forces `name = dir name` and sibling directories are
            // unique, so two same-name plugins in one tier cannot occur.
            if let Some(slot) = registry
                .plugins
                .iter()
                .position(|p| p.name == plugin.name)
            {
                // Check engines first: a plugin that needs a newer mx is
                // skipped, so it must not leave an "overrides" warning behind.
                if !engines_ok(&mut registry.warnings, &plugin) {
                    continue;
                }
                let from = registry.plugins[slot].origin.as_str();
                registry.warnings.push(format!(
                    "plugin `{}` from {} overrides {}",
                    plugin.name,
                    origin.as_str(),
                    from
                ));
                registry.plugins[slot] = plugin;
                continue;
            }
            if !engines_ok(&mut registry.warnings, &plugin) {
                continue;
            }
            registry.plugins.push(plugin);
        }
    }
    Ok(registry)
}

/// Whether `plugin`'s `engines` requirement is satisfied by this build.
///
/// A plugin that asks for a newer mx is skipped with a warning rather than
/// loaded and left to fail at the first call.
fn engines_ok(warnings: &mut Vec<String>, plugin: &Plugin) -> bool {
    match &plugin.engines {
        Some(engines) if !version_at_least(engines, util::version()) => {
            warnings.push(format!(
                "plugin `{}` requires mx {}, ignoring",
                plugin.name, engines
            ));
            false
        }
        _ => true,
    }
}

/// `mx plugins list`: one line per enabled plugin, or a JSON document.
///
/// The registry's warnings are reported by [`crate::config::Config::load`],
/// which every command runs first, so a skipped plugin is visible before the
/// table that omits it. The JSON shape is a contract: keys in this order, one
/// object per enabled plugin.
pub fn list(root: &Path, json: bool) -> Result<i32, String> {
    let registry = load(root)?;
    let enabled: Vec<&Plugin> = registry.plugins.iter().filter(|p| p.enabled).collect();
    if json {
        let mut out = String::from("{\"plugins\":[");
        for (i, plugin) in enabled.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str("{\"name\":");
            json_string_into(&mut out, &plugin.name);
            out.push_str(",\"kind\":");
            json_string_into(&mut out, plugin.kind.as_str());
            out.push_str(",\"origin\":");
            json_string_into(&mut out, plugin.origin.as_str());
            out.push_str(",\"enabled\":true,\"requires\":[");
            for (j, cap) in plugin.requires.iter().enumerate() {
                if j > 0 {
                    out.push(',');
                }
                json_string_into(&mut out, cap);
            }
            out.push_str("]}");
        }
        out.push_str("]}");
        println!("{}", out);
        return Ok(0);
    }
    if enabled.is_empty() && registry.invalid.is_empty() {
        println!("no plugin is configured (add .mx/plugins/<name>/plugin.toml)");
        return Ok(0);
    }
    let header = ["name", "kind", "origin", "status"];
    let mut rows: Vec<[String; 4]> = enabled
        .iter()
        .map(|p| {
            [
                util::display_safe(&p.name, false),
                p.kind.as_str().to_string(),
                p.origin.as_str().to_string(),
                "enabled".to_string(),
            ]
        })
        .collect();
    // A manifest that failed to load is shown as an `invalid` row with its
    // reason, never dropped silently (PLG-12). The reason trails the row.
    let invalid_rows: Vec<([String; 4], &str)> = registry
        .invalid
        .iter()
        .map(|p| {
            (
                [
                    util::display_safe(&p.name, false),
                    "-".to_string(),
                    p.origin.as_str().to_string(),
                    "invalid".to_string(),
                ],
                p.reason.as_str(),
            )
        })
        .collect();
    for row in &invalid_rows {
        rows.push(row.0.clone());
    }
    let mut widths = [
        util::display_width(header[0]),
        util::display_width(header[1]),
        util::display_width(header[2]),
    ];
    for row in &rows {
        for (i, width) in widths.iter_mut().enumerate() {
            *width = (*width).max(util::display_width(&row[i]));
        }
    }
    println!(
        "{:<w0$}  {:<w1$}  {:<w2$}  {}",
        header[0],
        header[1],
        header[2],
        header[3],
        w0 = widths[0],
        w1 = widths[1],
        w2 = widths[2]
    );
    for row in rows.iter().take(enabled.len()) {
        println!(
            "{:<w0$}  {:<w1$}  {:<w2$}  {}",
            row[0],
            row[1],
            row[2],
            row[3],
            w0 = widths[0],
            w1 = widths[1],
            w2 = widths[2]
        );
    }
    for (row, reason) in &invalid_rows {
        println!(
            "{:<w0$}  {:<w1$}  {:<w2$}  {}  {}",
            row[0],
            row[1],
            row[2],
            row[3],
            reason,
            w0 = widths[0],
            w1 = widths[1],
            w2 = widths[2]
        );
    }
    Ok(0)
}

/// `mx plugins show NAME`: every field of one plugin, enabled or not.
///
/// A disabled plugin is shown with `status: disabled`, because the point of
/// `show` is to explain why a plugin is not running. An unknown name is an
/// error naming the plugins that do exist.
pub fn show(root: &Path, name: &str) -> Result<i32, String> {
    let registry = load(root)?;
    let plugin = match registry.get(name) {
        Some(plugin) => plugin,
        None => {
            let mut known: Vec<&str> = registry.plugins.iter().map(|p| p.name.as_str()).collect();
            known.sort_unstable();
            let listed = if known.is_empty() {
                "none".to_string()
            } else {
                known.join(", ")
            };
            return Err(format!(
                "no plugin named `{}`; known plugins: {}",
                util::display_safe(name, false),
                listed
            ));
        }
    };
    println!("name:        {}", util::display_safe(&plugin.name, false));
    println!("kind:        {}", plugin.kind.as_str());
    println!("origin:      {}", plugin.origin.as_str());
    println!("schema:      {}", plugin.schema_version);
    println!(
        "path:        {}",
        display_path(&plugin.path)
    );
    println!(
        "status:      {}",
        if plugin.enabled { "enabled" } else { "disabled" }
    );
    println!(
        "description: {}",
        util::display_safe(&plugin.description, false)
    );
    println!("argv:        {}", join_args(&plugin.command));
    println!(
        "requires:    {}",
        if plugin.requires.is_empty() {
            "none".to_string()
        } else {
            plugin.requires.join(", ")
        }
    );
    if let Some(engines) = &plugin.engines {
        println!("engines:     {}", util::display_safe(engines, false));
    }
    println!("interval:    {}", plugin.interval);
    if plugin.hooks.iter().any(|(_, argv)| argv.is_some()) {
        println!("hooks:");
        for (label, argv) in plugin.hooks.iter() {
            if let Some(argv) = argv {
                println!("  {:<8}{}", label, join_args(argv));
            }
        }
    }
    Ok(0)
}

/// Join an argv for display, one space between elements.
fn join_args(args: &[String]) -> String {
    let mut out = String::new();
    for (i, arg) in args.iter().enumerate() {
        if i > 0 {
            out.push(' ');
        }
        util::display_safe_into(&mut out, arg, false);
    }
    out
}

/// Append `s` as a JSON string, quotes included.
///
/// Local on purpose: the plugin surface is the only place that prints plugin
/// JSON, and it must not depend on the registry's state-file encoder.
fn json_string_into(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 || (0x7f..=0x9f).contains(&(c as u32)) => {
                out.push_str(&format!("\\u{:04x}", c as u32))
            }
            c => out.push(c),
        }
    }
    out.push('"');
}