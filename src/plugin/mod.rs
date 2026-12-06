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
//!
//! The contract is split across submodules: the manifest model and constants
//! here, [`manifest`] for reading and validating one plugin, [`registry`] for
//! the on-disk lookup and the `list`/`show` surfaces, and [`panel`] for the
//! dashboard panel cache and runner.

mod manifest;
mod panel;
mod registry;

pub use manifest::{global_plugins_dir, validate, version_at_least};
pub use panel::{PanelCache, PanelData};
pub use registry::{list, load, show};

use crate::util;
use std::path::{Path, PathBuf};

/// The path as display-safe text: paths come from the file system, so they are
/// untrusted display data like any other external string.
fn display_path(path: &Path) -> String {
    util::display_safe(&path.display().to_string(), false)
}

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
    /// `~/.mx/plugins`, shared by every project.
    Global,
    /// `<root>/.mx/plugins`, this project only.
    Project,
}

impl Origin {
    /// The word `mx plugins list` prints.
    pub fn as_str(self) -> &'static str {
        match self {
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

/// One manifest that failed to load, kept so `mx plugins list` can show it.
///
/// A plugin the user wrote must never disappear silently (PLG-12): the reason
/// is a warning in [`Registry::warnings`] for the boot log, and a row here for
/// the listing.
#[derive(Clone, Debug)]
pub struct InvalidPlugin {
    /// Directory name the manifest was found under.
    pub name: String,
    /// Tier it was found in.
    pub origin: Origin,
    /// Why [`validate`] refused it.
    pub reason: String,
}

/// Every plugin that loaded, in load order, plus the problems met on the way.
#[derive(Clone, Debug, Default)]
pub struct Registry {
    /// Loaded plugins, global first then project.
    pub plugins: Vec<Plugin>,
    /// One line per manifest that was skipped or overridden.
    pub warnings: Vec<String>,
    /// Manifests that failed validation, with the reason, in load order.
    pub invalid: Vec<InvalidPlugin>,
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