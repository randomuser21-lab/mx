//! The plugin contract.
//!
//! A plugin is a directory holding a `plugin.toml`: a name, a kind, the argv
//! that runs it, and the capabilities it needs. This module owns the manifest
//! model ([`Plugin`], [`Kind`], [`Hooks`]), the rules a manifest must satisfy
//! ([`validate`]), and the on-disk lookup order ([`load`]): the global
//! `~/.mx/plugins` first, then the project's `.mx/plugins`, a project plugin
//! overriding a global one of the same name.
//!
//! Loading never blocks the boot: a broken manifest becomes a warning in
//! [`Registry::warnings`] and the rest of the plugins still load. Only a
//! duplicate name inside one directory is an error, because the caller cannot
//! tell which of the two it would run.
//!
//! The module depends on [`crate::config`] for the TOML subset and
//! [`crate::util`] for paths, versions and display sanitizing; nothing else.
//! A broken manifest is a warning in [`Registry::warnings`], which
//! [`crate::config::Config::load`] reports; nothing here prints.

use crate::config;
use crate::util;
use std::collections::VecDeque;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Version of the manifest schema this build reads.
///
/// A manifest may pin `schema_version`; one written for a newer schema is
/// refused by [`validate`], because the file is the plugin's whole contract and
/// reading it with this build's defaults would silently change its meaning.
pub const SCHEMA_VERSION: u32 = 1;

/// Capabilities a plugin may list in `requires`.
///
/// A capability is a promise the plugin makes about the surface it touches:
/// `STATUS` to read or report worker status, `ARGV` to build a harness command
/// line. Anything else is a typo or a plugin written for a newer mx.
pub const CAPS: &[&str] = &["STATUS", "ARGV"];

/// Verbs a plugin may never replace.
///
/// Every verb `main` dispatches is listed, not only the ones that move or kill
/// sessions: a plugin named `config` or `status` would load, list and validate
/// perfectly, then never run, because the core arm answers first.
pub const PROTECTED_VERBS: &[&str] = &[
    // Sessions: moving, killing, reattaching.
    "spawn",
    "new",
    "restart",
    "kill",
    "rm",
    "delete",
    "restore",
    "worker",
    "workers",
    "list",
    "ls",
    "open",
    "attach",
    "go",
    "send",
    "message",
    "capture",
    "tail",
    "read",
    "wait",
    "status",
    "back",
    "home",
    // The surfaces themselves.
    "tui",
    "dashboard",
    "plugins",
    "plugin",
    "config",
    "mcp",
    "doctor",
    "install",
    "init",
    "help",
    // Reading the machine.
    "log",
    "logs",
    "history",
    "master",
    "models",
    "objective",
    "objectives",
    "feedback",
    "feedbacks",
    "lock",
    "orchestrator-prompt",
    "prompt",
    "orchestrator-skill",
    "supervision",
];

/// What a plugin is mounted as.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    /// A new `mx <verb>` subcommand.
    Cli,
    /// A dashboard panel.
    Panel,
    /// A tool exposed to the harnesses.
    Tool,
    /// A harness driver.
    Harness,
    /// A callback at a lifecycle point.
    Hook,
}

impl Kind {
    /// The manifest spelling, and the word `mx plugins list` prints.
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Cli => "cli",
            Kind::Panel => "panel",
            Kind::Tool => "tool",
            Kind::Harness => "harness",
            Kind::Hook => "hook",
        }
    }

    /// Parse the manifest spelling. Exact and lowercase: `CLI` is a typo, not
    /// a kind, and is reported as an unknown kind rather than silently
    /// upper-cased.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "cli" => Some(Kind::Cli),
            "panel" => Some(Kind::Panel),
            "tool" => Some(Kind::Tool),
            "harness" => Some(Kind::Harness),
            "hook" => Some(Kind::Hook),
            _ => None,
        }
    }
}

/// Lifecycle callbacks a plugin may attach to.
///
/// Each field is an argv, absent when the manifest does not declare it. A hook
/// is data, not a shell string: the argv is run as given, so nothing is
/// interpreted twice.
#[derive(Clone, Debug, Default)]
pub struct Hooks {
    /// Run when a worker's status is read.
    pub status: Option<Vec<String>>,
    /// Run when the plugin is installed or upgraded.
    pub install: Option<Vec<String>>,
    /// Run by `mx doctor`.
    pub doctor: Option<Vec<String>>,
    /// Run after a worker is spawned.
    pub spawn: Option<Vec<String>>,
    /// Run when the MCP server starts.
    pub mcp: Option<Vec<String>>,
}

impl Hooks {
    /// Every hook label, in the order validation and `show` present them.
    ///
    /// The single source for the label list: messages that name the known
    /// hooks build their text from this, so adding a hook is one edit in
    /// [`Hooks::iter`] plus this array.
    pub const ALL: [&str; 5] = ["status", "install", "doctor", "spawn", "mcp"];

    /// Each hook's label and declared argv, in [`Hooks::ALL`] order.
    ///
    /// The one place the five fields are enumerated: validation and `show`
    /// walk this instead of repeating the list, so a new hook cannot be added
    /// to the struct and forgotten at a call site.
    pub fn iter(&self) -> impl Iterator<Item = (&'static str, Option<&Vec<String>>)> + '_ {
        [
            ("status", self.status.as_ref()),
            ("install", self.install.as_ref()),
            ("doctor", self.doctor.as_ref()),
            ("spawn", self.spawn.as_ref()),
            ("mcp", self.mcp.as_ref()),
        ]
        .into_iter()
    }
}

/// Where a plugin was found.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Origin {
    /// Compiled into the binary; not read from disk.
    Embedded,
    /// `~/.mx/plugins`, shared by every project.
    Global,
    /// `<root>/.mx/plugins`, this project only.
    Project,
}

impl Origin {
    /// The word `mx plugins list` prints.
    pub fn as_str(self) -> &'static str {
        match self {
            Origin::Embedded => "embedded",
            Origin::Global => "global",
            Origin::Project => "project",
        }
    }
}

/// One plugin as declared by its manifest.
#[derive(Clone, Debug)]
pub struct Plugin {
    /// Directory name, and the name the plugin is addressed by.
    pub name: String,
    /// What the plugin is mounted as.
    pub kind: Kind,
    /// One line of help text.
    pub description: String,
    /// The argv that runs the plugin. Non-empty.
    pub command: Vec<String>,
    /// Capabilities the plugin needs, each one of [`CAPS`].
    pub requires: Vec<String>,
    /// Whether the plugin is active. A disabled plugin is still listed and
    /// shown, it just does not run.
    pub enabled: bool,
    /// How the plugin wires MCP for a harness of the same name: `claude`,
    /// `codex`, or `none` (absent = `none`). Read by `mcpconfig::setup_for`.
    pub mcp: Option<String>,
    /// Manifest schema version the plugin was written against.
    pub schema_version: u32,
    /// Required mx version, `MAJOR.MINOR`, when the manifest pins one.
    pub engines: Option<String>,
    /// Panel refresh interval in seconds. 0 for every other kind.
    pub interval: u64,
    /// Lifecycle callbacks.
    pub hooks: Hooks,
    /// Directory holding the manifest.
    pub path: PathBuf,
    /// Where the plugin was found.
    pub origin: Origin,
}

/// Every plugin that loaded, in load order, plus the problems met on the way.
#[derive(Clone, Debug, Default)]
pub struct Registry {
    /// Loaded plugins, global first then project.
    pub plugins: Vec<Plugin>,
    /// One line per manifest that was skipped or overridden.
    pub warnings: Vec<String>,
}

impl Registry {
    /// The plugin called `name`, enabled or not, from any origin.
    pub fn get(&self, name: &str) -> Option<&Plugin> {
        self.plugins.iter().find(|p| p.name == name)
    }

    /// The enabled plugins of one kind, in load order.
    pub fn of_kind(&self, kind: Kind) -> impl Iterator<Item = &Plugin> {
        self.plugins
            .iter()
            .filter(move |p| p.kind == kind && p.enabled)
    }

    /// The enabled plugins that add a verb, in load order.
    ///
    /// The dispatch reads the registry by name, so this iterator is the
    /// contract's enumeration of the same set rather than a hot path.
    #[allow(dead_code)]
    pub fn verbs(&self) -> impl Iterator<Item = &Plugin> {
        self.plugins
            .iter()
            .filter(|p| p.kind == Kind::Cli && p.enabled)
    }
}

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
/// `path` empty and `origin` [`Origin::Embedded`].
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
                    registry.warnings.push(e);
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
    if enabled.is_empty() {
        println!("no plugin is configured (add .mx/plugins/<name>/plugin.toml)");
        return Ok(0);
    }
    let header = ["name", "kind", "origin", "status"];
    let rows: Vec<[String; 4]> = enabled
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
    for row in &rows {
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
        util::display_safe(&plugin.path.display().to_string(), false)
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

/// The path as display-safe text: paths come from the file system, so they are
/// untrusted display data like any other external string.
fn display_path(path: &Path) -> String {
    util::display_safe(&path.display().to_string(), false)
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

/// `^[a-z0-9][a-z0-9-]{0,31}$`.
fn is_slug(s: &str) -> bool {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) if c.is_ascii_lowercase() || c.is_ascii_digit() => {}
        _ => return false,
    }
    s.len() <= 32 && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// Cap on the lines one panel keeps: a panel is a glance, not a log.
const PANEL_MAX_LINES: usize = 64;
/// Cap on the bytes one panel read touches, stdout and stderr alike.
const PANEL_MAX_BYTES: u64 = 8 << 10;
/// How long one panel may run before it is killed.
const PANEL_TIMEOUT: Duration = Duration::from_secs(5);
/// How often a panel that is still running is polled.
const PANEL_POLL: Duration = Duration::from_millis(10);
/// How long a reader thread gets to hand over what it read once the child is
/// gone. Bounded, because a grandchild holding the pipe must not hold the tick.
const PANEL_READ_GRACE: Duration = Duration::from_millis(100);

/// One panel's latest output, ready to draw.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PanelData {
    /// Plugin name, so two panels never blur together.
    pub name: String,
    /// What the panel is called on screen: the manifest description, or the
    /// name when the manifest carries none.
    pub title: String,
    /// The panel's own lines, sanitized and clipped.
    pub lines: Vec<String>,
    /// Why the panel has nothing to show, when it failed.
    pub error: Option<String>,
}

/// Cached panel output: one entry per enabled panel plugin, plus the instant
/// each was last run.
///
/// The cache is what makes a panel cheap: the dashboard asks for a refresh
/// every tick, and only a plugin whose `interval` has elapsed is run again.
#[derive(Debug, Default)]
pub struct PanelCache {
    data: Vec<PanelData>,
    last: VecDeque<(String, Instant)>,
}

impl PanelCache {
    /// The panels to draw, in load order.
    pub fn data(&self) -> &[PanelData] {
        &self.data
    }

    /// Run every enabled panel whose interval elapsed, keep the others.
    ///
    /// A plugin that vanished from the registry loses its entry. A plugin that
    /// fails keeps an empty `lines` and a filled `error`, so a broken panel is
    /// visible instead of fatal. An idle tick allocates nothing: the registry
    /// is walked through [`Registry::of_kind`], never copied.
    pub fn refresh(&mut self, root: &Path, plugins: &Registry) {
        let now = Instant::now();
        // One pass over the registry, not one per retain/loop: a panel-heavy
        // registry used to re-filter the whole plugin list three times a tick.
        let panels: Vec<&Plugin> = plugins.of_kind(Kind::Panel).collect();
        self.data.retain(|data| panels.iter().any(|p| p.name == data.name));
        self.last.retain(|(name, _)| panels.iter().any(|p| p.name == *name));
        for plugin in panels {
            let due = match self.last.iter().find(|(name, _)| *name == plugin.name) {
                Some((_, at)) => now.duration_since(*at).as_secs() >= plugin.interval,
                None => true,
            };
            if !due {
                continue;
            }
            let data = run_panel(root, plugin);
            // Stamp after the run: a panel that took 5 s to time out would
            // otherwise be immediately due again with the pre-run `now`.
            let stamped = Instant::now();
            match self.data.iter_mut().find(|data| data.name == plugin.name) {
                Some(slot) => *slot = data,
                None => self.data.push(data),
            }
            match self.last.iter_mut().find(|(name, _)| *name == plugin.name) {
                Some(slot) => slot.1 = stamped,
                None => self.last.push_back((plugin.name.clone(), stamped)),
            }
        }
    }
}

/// Run one panel plugin once and read what it printed.
///
/// stdout is capped at [`PANEL_MAX_BYTES`] and [`PANEL_MAX_LINES`] lines, and
/// stdout and stderr are each drained on their own thread so a chatty plugin
/// cannot fill a pipe and wedge the read. The whole run is bounded by
/// [`PANEL_TIMEOUT`]: a panel that outlives it is killed and reaped. The panel
/// runs in its own process group, and the group is killed if a reader is still
/// blocked once the child is gone, so a grandchild that inherited the pipe and
/// never closed it dies too: the pipe closes, the reader reaches EOF and ends,
/// and no thread is left blocked in `read_to_end` after the run. Every failure
/// path returns a `PanelData` with an `error`: a panel that cannot run is drawn
/// as a problem, never as a panic.
fn run_panel(root: &Path, plugin: &Plugin) -> PanelData {
    let mut data = PanelData {
        name: plugin.name.clone(),
        title: if plugin.description.trim().is_empty() {
            plugin.name.clone()
        } else {
            plugin.description.clone()
        },
        lines: Vec::new(),
        error: None,
    };
    let mut command = Command::new(&plugin.command[0]);
    command
        .args(&plugin.command[1..])
        .current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // Put the panel in its own process group so the whole group can be killed
    // after the child exits, reaping any grandchild that inherited the pipe.
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(e) => {
            data.error = Some(format!(
                "{}: {}",
                util::display_safe(&plugin.command[0], false),
                e
            ));
            return data;
        }
    };
    let pid = child.id();
    let (stx, srx) = std::sync::mpsc::channel();
    if let Some(err) = child.stderr.take() {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = err.take(PANEL_MAX_BYTES).read_to_end(&mut buf);
            let _ = stx.send(buf);
        });
    }
    // stdout is read on a thread of its own, and neither reader is ever
    // joined: a panel that hangs, or a grandchild that inherited the pipe,
    // must not be able to wedge the dashboard tick. Each reader sends what it
    // read once its pipe closes; the receives below are bounded, and a group
    // whose pipe is still held is killed so the reader can reach EOF.
    let (tx, rx) = std::sync::mpsc::channel();
    if let Some(stdout) = child.stdout.take() {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = stdout.take(PANEL_MAX_BYTES).read_to_end(&mut buf);
            let _ = tx.send(buf);
        });
    }
    let deadline = Instant::now() + PANEL_TIMEOUT;
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(PANEL_POLL),
            Ok(None) => {
                // The panel never returned: kill its whole group (so no
                // grandchild is left holding the pipe), then reap it, so no
                // zombie is left behind.
                timed_out = true;
                kill_process_group(pid);
                let _ = child.kill();
                break child.wait();
            }
            Err(e) => break Err(e),
        }
    };
    // The child is gone (exited, or killed and reaped above). A reader sends
    // what it read once its pipe closes; a grandchild that inherited the pipe
    // and never closed it keeps that reader blocked, so kill the group to
    // close it. Bounded throughout, so a survivor can never hold the tick.
    let mut out = rx.recv_timeout(PANEL_READ_GRACE).ok();
    let mut stderr = srx.recv_timeout(PANEL_READ_GRACE).ok();
    if out.is_none() || stderr.is_none() {
        kill_process_group(pid);
        if out.is_none() {
            out = rx.recv_timeout(PANEL_READ_GRACE).ok();
        }
        if stderr.is_none() {
            stderr = srx.recv_timeout(PANEL_READ_GRACE).ok();
        }
    }
    let out = out.unwrap_or_default();
    let stderr = stderr.unwrap_or_default();
    data.lines = String::from_utf8_lossy(&out)
        .lines()
        .take(PANEL_MAX_LINES)
        .map(|line| util::display_safe(line.trim_end(), false))
        .collect();
    while data.lines.last().is_some_and(|line| line.is_empty()) {
        data.lines.pop();
    }
    if timed_out {
        data.error = Some("timed out".to_string());
    } else {
        match status {
            Ok(status) if status.success() => {}
            Ok(status) => {
                data.error = Some(match status.code() {
                    Some(code) => format!("exit {code}"),
                    None => "killed by a signal".to_string(),
                });
            }
            Err(e) => data.error = Some(format!("wait: {e}")),
        }
    }
    if data.error.is_none() {
        // stderr is a note, not a verdict: a panel that prints valid lines and
        // a warning must still show its lines. Only a panel with nothing on
        // stdout is an error.
        let stderr = String::from_utf8_lossy(&stderr);
        let stderr = stderr.trim();
        if !stderr.is_empty() && data.lines.is_empty() {
            data.error = Some(util::display_safe(stderr, false));
        }
    }
    data
}

/// Kill the process group led by `pid`, so no grandchild survives the panel.
///
/// Best effort and libc-free: the child was started with `process_group(0)`, so
/// its group id is its pid and `kill -KILL -<pid>` targets the whole group. A
/// missing `kill` binary or an already-gone group is ignored; the bounded
/// receives in `run_panel` mean a survivor can never hang the tick.
#[cfg(unix)]
fn kill_process_group(pid: u32) {
    let _ = Command::new("kill")
        .arg("-KILL")
        .arg(format!("-{pid}"))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

#[cfg(not(unix))]
fn kill_process_group(_pid: u32) {}

#[cfg(test)]
mod tests {
    use super::*;

    /// A panel plugin with `argv` as its command, for `run_panel`.
    fn panel(root: &Path, argv: &[&str]) -> Plugin {
        Plugin {
            name: "panel-test".into(),
            kind: Kind::Panel,
            description: "a panel".into(),
            command: argv.iter().map(|s| s.to_string()).collect(),
            requires: Vec::new(),
            enabled: true,
            mcp: None,
            schema_version: SCHEMA_VERSION,
            engines: None,
            interval: 1,
            hooks: Hooks::default(),
            path: root.join("plugin.toml"),
            origin: Origin::Project,
        }
    }

    #[test]
    fn run_panel_collects_stdout_lines() {
        let root = util::TempRoot::new("panel-lines");
        let data = run_panel(root.path(), &panel(root.path(), &["printf", "one\\ntwo\\n"]));
        assert!(data.error.is_none(), "{:?}", data.error);
        assert_eq!(data.lines, vec!["one", "two"]);
    }

    #[test]
    fn run_panel_caps_lines_at_the_limit() {
        let root = util::TempRoot::new("panel-cap");
        // 100 numbered lines; only PANEL_MAX_LINES survive.
        let body = "for i in $(seq 1 100); do echo \"$i\"; done";
        let data = run_panel(root.path(), &panel(root.path(), &["sh", "-c", body]));
        assert!(data.error.is_none(), "{:?}", data.error);
        assert_eq!(data.lines.len(), PANEL_MAX_LINES);
    }

    #[test]
    fn run_panel_reports_a_non_zero_exit() {
        let root = util::TempRoot::new("panel-exit");
        let data = run_panel(root.path(), &panel(root.path(), &["sh", "-c", "exit 3"]));
        assert_eq!(data.error.as_deref(), Some("exit 3"));
    }

    #[test]
    fn run_panel_kills_a_panel_that_outlives_the_timeout() {
        let root = util::TempRoot::new("panel-timeout");
        // Sleeps past PANEL_TIMEOUT; the panel must be killed, not hang.
        let data = run_panel(root.path(), &panel(root.path(), &["sleep", "30"]));
        assert_eq!(data.error.as_deref(), Some("timed out"));
    }

    #[test]
    fn run_panel_does_not_hang_when_a_grandchild_holds_the_pipe() {
        let root = util::TempRoot::new("panel-grandchild");
        // The shell exits at once but leaves a grandchild holding stdout open:
        // the old reader threads blocked in read_to_end and leaked one thread
        // per refresh. The panel must return promptly, with the line it printed.
        let start = Instant::now();
        let data = run_panel(
            root.path(),
            &panel(root.path(), &["sh", "-c", "sleep 5 & echo hi; exit 0"]),
        );
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "run_panel hung on a grandchild-held pipe"
        );
        assert!(data.error.is_none(), "{:?}", data.error);
        assert_eq!(data.lines, vec!["hi"]);
    }

    /// A panel plugin with a custom name, interval and argv, for `refresh`.
    fn panel_cfg(root: &Path, name: &str, interval: u64, argv: &[&str]) -> Plugin {
        Plugin {
            name: name.into(),
            kind: Kind::Panel,
            description: "a panel".into(),
            command: argv.iter().map(|s| s.to_string()).collect(),
            requires: Vec::new(),
            enabled: true,
            mcp: None,
            schema_version: SCHEMA_VERSION,
            engines: None,
            interval,
            hooks: Hooks::default(),
            path: root.join("plugin.toml"),
            origin: Origin::Project,
        }
    }

    /// A registry holding exactly `plugins`, no warnings.
    fn registry_of(plugins: Vec<Plugin>) -> Registry {
        Registry {
            plugins,
            warnings: Vec::new(),
        }
    }

    #[test]
    fn refresh_skips_a_panel_whose_interval_has_not_elapsed() {
        let root = util::TempRoot::new("panel-gating");
        // The panel appends one line per run, so the file counts its runs.
        let counter = root.path().join("runs");
        let script = format!("echo x >> {}", counter.display());
        let plugin = panel_cfg(root.path(), "gate", 5, &["sh", "-c", script.as_str()]);
        let reg = registry_of(vec![plugin]);
        let mut cache = PanelCache::default();

        // First tick: `last` has no entry, so the panel is due and runs once.
        cache.refresh(root.path(), &reg);
        assert_eq!(cache.data().len(), 1, "first refresh must run the panel");
        assert_eq!(fs::read_to_string(&counter).unwrap().lines().count(), 1);

        // The 5 s interval has not elapsed: no relaunch, but the cached entry
        // must survive the idle tick.
        cache.refresh(root.path(), &reg);
        assert_eq!(cache.data().len(), 1, "an idle tick must keep the cached panel");
        assert_eq!(
            fs::read_to_string(&counter).unwrap().lines().count(),
            1,
            "a panel was re-run before its interval elapsed"
        );
    }

    #[test]
    fn refresh_drops_a_panel_that_vanished_from_the_registry() {
        let root = util::TempRoot::new("panel-vanish");
        let plugin = panel_cfg(root.path(), "gone", 5, &["true"]);
        let mut cache = PanelCache::default();

        cache.refresh(root.path(), &registry_of(vec![plugin]));
        assert_eq!(cache.data().len(), 1, "the panel must be cached after the first refresh");

        // The plugin is gone from the registry: its cached entry must be dropped,
        // never leaked.
        cache.refresh(root.path(), &registry_of(Vec::new()));
        assert!(
            cache.data().is_empty(),
            "a vanished panel leaked its cache entry: {:?}",
            cache.data()
        );
    }
}
