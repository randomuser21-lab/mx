mod brief;
mod build;
mod parse;
mod spec;
mod value;

pub use brief::{brief, default_config_text, orchestrator_instructions};
pub use build::expand;
pub(crate) use value::parse_plugin;
#[cfg(test)]
pub(crate) use value::unquote;

use self::parse::parse_file;
use self::spec::builtin_harnesses;
use crate::util::{display_safe, global_config_path, project_config_path};
use std::path::Path;

#[derive(Clone, Debug)]
pub struct Harness {
    pub name: String,
    pub label: String,
    pub command: String,
    pub args: Vec<String>,
    pub prompt: String,
    /// Arguments that receive the mx system brief via the {brief} placeholder.
    /// OMP leaves this empty because its extension reads MX_BRIEF instead.
    pub brief_args: Vec<String>,
    /// Arguments used instead of the task prompt when resuming a saved
    /// conversation. Empty means the harness has no resume mode.
    pub resume_args: Vec<String>,
    /// Arguments that pin a model, expanded with `{model}`. Empty means the
    /// harness cannot take a model on its command line; spawning one with
    /// `--model` is then an error instead of a silently ignored flag.
    pub model_args: Vec<String>,
    /// Model names this harness documents. `mx models` prints them when the
    /// harness has no `models_command` of its own.
    pub models: Vec<String>,
    /// Command whose stdout lists the harness's models, one per line, or a
    /// JSON document when `models_json_key` is set. An argv array, not a
    /// shell string, so nothing is interpreted twice.
    pub models_command: Vec<String>,
    /// Key to collect from `models_command` JSON output, in document order,
    /// for harnesses that print their catalog as JSON (OMP: one `selector`
    /// string per model object, fx: one `ids` array of names).
    pub models_json_key: String,
    /// 1-based whitespace-separated column of `models_command` output that
    /// holds the model name, for harnesses that print a table (unharnessed:
    /// `provider  model  context  ...`). 0 means the output is one name per
    /// line. Ignored when `models_json_key` is set.
    pub models_column: usize,
    /// Non-empty lines to drop from the top of `models_command` output before
    /// reading it: a table's header row (unharnessed prints one).
    pub models_skip_lines: usize,
    /// False removes the harness from this machine: spawn, restart, `mx models`
    /// and `mx doctor` act as if it were not configured.
    pub enabled: bool,
}

#[derive(Clone, Debug)]
pub struct General {
    pub default_harness: String,
    pub return_key: String,
    pub status_hint: bool,
    pub session_prefix: String,
    pub orchestrator_session: String,
    pub socket: String,
    /// Inject the mx brief into each agent's harness.
    pub brief: bool,
    /// Extra project-specific instructions appended to the brief.
    pub brief_extra: String,
    /// Maximum nesting depth for agent-to-agent spawning. 0 disables spawning
    /// from inside an agent.
    pub max_depth: usize,
    /// Recreate workers whose tmux session disappeared (for example after a
    /// reboot) when the dashboard starts.
    pub restore_on_start: bool,
    /// How many times mx re-checks a worker whose provider keeps failing a
    /// turn (for example `503 all providers failed`) before it gives up and
    /// marks the worker `error`. 0 disables the retry and errors on the first
    /// sighting.
    pub turn_retry_max: u32,
    /// Base delay, in milliseconds, between turn-failure re-checks. The wait
    /// grows as `base * 2**(attempt-1)`, capped at 30 s, so the default
    /// 1000 ms backoff is 1 s, 2 s, 4 s.
    pub turn_retry_backoff_ms: u64,
    /// Seconds a `running` worker may go without activity before mx surfaces
    /// it as `waiting` so a stuck worker is visible. 0 disables the check.
    pub idle_timeout_secs: u64,
    /// Spawn with `--approve` by default: every worker waits for an explicit
    /// `mx worker approve` before its harness starts. Off by default, so the
    /// flag stays the way one spawn asks for a human.
    pub default_approve: bool,
    /// Seconds a pending worker may wait for approval before it is denied.
    /// 0 disables the deadline.
    pub approve_timeout_secs: u64,
}

#[derive(Clone, Debug)]
pub struct Config {
    pub general: General,
    pub harnesses: Vec<Harness>,
    /// Every plugin that loaded, in load order. A plugin of kind `harness` is
    /// also merged into `harnesses`, so it spawns like a built-in.
    pub plugins: crate::plugin::Registry,
}

#[derive(Clone, Debug, Default)]
struct GeneralLayer {
    default_harness: Option<String>,
    return_key: Option<String>,
    status_hint: Option<bool>,
    session_prefix: Option<String>,
    orchestrator_session: Option<String>,
    socket: Option<String>,
    brief: Option<bool>,
    brief_extra: Option<String>,
    max_depth: Option<usize>,
    restore_on_start: Option<bool>,
    turn_retry_max: Option<u32>,
    turn_retry_backoff_ms: Option<u64>,
    idle_timeout_secs: Option<u64>,
    default_approve: Option<bool>,
    approve_timeout_secs: Option<u64>,
}

#[derive(Clone, Debug, Default)]
struct HarnessLayer {
    name: String,
    label: Option<String>,
    command: Option<String>,
    args: Option<Vec<String>>,
    prompt: Option<String>,
    brief_args: Option<Vec<String>>,
    resume_args: Option<Vec<String>>,
    model_args: Option<Vec<String>>,
    models: Option<Vec<String>>,
    models_command: Option<Vec<String>>,
    models_json_key: Option<String>,
    models_column: Option<usize>,
    models_skip_lines: Option<usize>,
    enabled: Option<bool>,
}

#[derive(Clone, Debug, Default)]
struct PluginLayer {
    name: Option<String>,
    kind: Option<String>,
    description: Option<String>,
    command: Option<Vec<String>>,
    requires: Option<Vec<String>>,
    enabled: Option<bool>,
    mcp: Option<String>,
    schema_version: Option<u32>,
    engines: Option<String>,
    interval: Option<u64>,
    hooks: PluginHookLayer,
}

#[derive(Clone, Debug, Default)]
struct PluginHookLayer {
    status: Option<Vec<String>>,
    install: Option<Vec<String>>,
    doctor: Option<Vec<String>>,
    spawn: Option<Vec<String>>,
    mcp: Option<Vec<String>>,
}

#[derive(Clone, Debug, Default)]
struct Layer {
    general: GeneralLayer,
    harnesses: Vec<HarnessLayer>,
    plugin: PluginLayer,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            general: General {
                default_harness: "claude".to_string(),
                return_key: "O".to_string(),
                status_hint: true,
                session_prefix: "mx-".to_string(),
                orchestrator_session: String::new(),
                socket: String::new(),
                brief: true,
                brief_extra: String::new(),
                max_depth: 4,
                restore_on_start: false,
                turn_retry_max: 3,
                turn_retry_backoff_ms: 1000,
                idle_timeout_secs: 0,
                default_approve: false,
                approve_timeout_secs: 0,
            },
            harnesses: builtin_harnesses(),
            plugins: Default::default(),
        }
    }
}

/// Layer one optional onto a target: a `Some` from the overlay replaces the
/// value, a `None` leaves the existing value untouched. This is the whole of
/// config layering for a single field.
fn overlay<T>(target: &mut T, layer: Option<T>) {
    if let Some(v) = layer {
        *target = v;
    }
}

impl Config {
    pub fn load(project_root: &Path) -> Result<Config, String> {
        let mut cfg = Config::default();
        let global = global_config_path();
        if global.exists() {
            let layer = parse_file(&global)?;
            cfg.apply(layer);
        }
        let project = project_config_path(project_root);
        if project.exists() {
            let layer = parse_file(&project)?;
            cfg.apply(layer);
        }
        let plugins = crate::plugin::load(project_root)?;
        // A broken manifest must not be silent: `mx config` and `mx doctor`
        // are how a user diagnoses a plugin that never loaded, and the
        // registry's warnings are the only record of why.
        for warning in &plugins.warnings {
            crate::log::warning("plugin", warning);
        }
        // Iterate every harness plugin, enabled or not: a disabled same-name
        // plugin must still be able to disable the built-in it shadows.
        for p in plugins.plugins.iter().filter(|p| p.kind == crate::plugin::Kind::Harness) {
            let label = if p.description.trim().is_empty() {
                p.name.clone()
            } else {
                p.description.clone()
            };
            if let Some(existing) = cfg.harnesses.iter_mut().find(|h| h.name == p.name) {
                crate::log::warning(
                    "plugin",
                    &format!("harness `{}` from plugin overrides the configured harness", p.name),
                );
                // A plugin may retarget a harness but must not disable the
                // default one: `normalize` would then fail and block every
                // command, which breaks "loading never blocks the boot".
                let enabled = if !p.enabled
                    && p.name == cfg.general.default_harness
                {
                    crate::log::warning(
                        "plugin",
                        &format!("harness `{}` is the default and stays enabled", p.name),
                    );
                    true
                } else {
                    p.enabled
                };
                // Overlay only what the manifest declares: a same-name plugin
                // keeps the built-in's resume/model/brief argv and status
                // source, which the flat manifest cannot re-declare. A wholesale
                // replace left a resumed worker without its `--resume` flag.
                existing.label = label;
                existing.command = p.command[0].clone();
                existing.args = p.command[1..].to_vec();
                existing.enabled = enabled;
            } else if p.enabled {
                // A disabled plugin with a new name is inert: it must not add a
                // harness that is switched off before it is ever used.
                cfg.harnesses.push(Harness {
                    label,
                    name: p.name.clone(),
                    command: p.command[0].clone(),
                    args: p.command[1..].to_vec(),
                    prompt: "{task}".into(),
                    brief_args: vec![],
                    resume_args: vec![],
                    model_args: vec![],
                    models: vec![],
                    models_command: vec![],
                    models_json_key: String::new(),
                    models_column: 0,
                    models_skip_lines: 0,
                    enabled: p.enabled,
                });
            }
        }
        cfg.plugins = plugins;
        // The merge happens before `normalize` so a plugin harness can be the
        // default harness: it is a harness like any other, and a default that
        // only names built-ins would make half the point of the plugin surface
        // moot.
        cfg.normalize()?;
        Ok(cfg)
    }

    fn apply(&mut self, layer: Layer) {
        let g = &mut self.general;
        overlay(&mut g.default_harness, layer.general.default_harness);
        overlay(&mut g.return_key, layer.general.return_key);
        overlay(&mut g.status_hint, layer.general.status_hint);
        overlay(&mut g.session_prefix, layer.general.session_prefix);
        overlay(
            &mut g.orchestrator_session,
            layer.general.orchestrator_session,
        );
        overlay(&mut g.socket, layer.general.socket);
        overlay(&mut g.brief, layer.general.brief);
        overlay(&mut g.brief_extra, layer.general.brief_extra);
        overlay(&mut g.max_depth, layer.general.max_depth);
        overlay(&mut g.restore_on_start, layer.general.restore_on_start);
        overlay(&mut g.turn_retry_max, layer.general.turn_retry_max);
        overlay(
            &mut g.turn_retry_backoff_ms,
            layer.general.turn_retry_backoff_ms,
        );
        overlay(&mut g.idle_timeout_secs, layer.general.idle_timeout_secs);
        overlay(&mut g.default_approve, layer.general.default_approve);
        overlay(
            &mut g.approve_timeout_secs,
            layer.general.approve_timeout_secs,
        );
        for h in layer.harnesses {
            if let Some(existing) = self.harnesses.iter_mut().find(|x| x.name == h.name) {
                overlay(&mut existing.label, h.label);
                overlay(&mut existing.command, h.command);
                overlay(&mut existing.args, h.args);
                overlay(&mut existing.prompt, h.prompt);
                overlay(&mut existing.brief_args, h.brief_args);
                overlay(&mut existing.resume_args, h.resume_args);
                overlay(&mut existing.model_args, h.model_args);
                overlay(&mut existing.models, h.models);
                overlay(&mut existing.models_command, h.models_command);
                overlay(&mut existing.models_json_key, h.models_json_key);
                overlay(&mut existing.models_column, h.models_column);
                overlay(&mut existing.models_skip_lines, h.models_skip_lines);
                overlay(&mut existing.enabled, h.enabled);
            } else {
                let command = h.command.unwrap_or_else(|| h.name.clone());
                self.harnesses.push(Harness {
                    label: h.label.unwrap_or_else(|| h.name.clone()),
                    name: h.name,
                    command,
                    args: h.args.unwrap_or_default(),
                    prompt: h.prompt.unwrap_or_else(|| "{task}".to_string()),
                    brief_args: h.brief_args.unwrap_or_default(),
                    resume_args: h.resume_args.unwrap_or_default(),
                    model_args: h.model_args.unwrap_or_default(),
                    models: h.models.unwrap_or_default(),
                    models_command: h.models_command.unwrap_or_default(),
                    models_json_key: h.models_json_key.unwrap_or_default(),
                    models_column: h.models_column.unwrap_or(0),
                    models_skip_lines: h.models_skip_lines.unwrap_or(0),
                    enabled: h.enabled.unwrap_or(true),
                });
            }
        }
    }

    fn normalize(&mut self) -> Result<(), String> {
        if self.harnesses.is_empty() {
            return Err("no harness is configured".to_string());
        }
        for h in &mut self.harnesses {
            if h.name.trim().is_empty() {
                return Err("a harness has an empty name".to_string());
            }
            if h.command.trim().is_empty() {
                return Err(format!(
                    "harness `{}` has an empty command",
                    display_safe(&h.name, false)
                ));
            }
            // Older mx versions passed the brief to OMP through
            // --append-system-prompt, which masked .omp/APPEND_SYSTEM.md.
            // Migrate only that exact historical value; a custom vector stays.
            if h.name == "omp"
                && h.brief_args == ["--append-system-prompt".to_string(), "{brief}".to_string()]
            {
                h.brief_args.clear();
            }
        }
        // A disabled harness is absent everywhere (see `harness`), so it cannot
        // be the default either: such a config would load and then fail on
        // every spawn, restart and `mx models`.
        if !self
            .harnesses
            .iter()
            .any(|h| h.enabled && h.name == self.general.default_harness)
        {
            return Err(format!(
                "default_harness `{}` is not an enabled harness (available: {})",
                display_safe(&self.general.default_harness, false),
                self.harnesses
                    .iter()
                    .filter(|h| h.enabled)
                    .map(|h| display_safe(&h.name, false))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        if self.general.session_prefix.trim().is_empty() {
            self.general.session_prefix = "mx-".to_string();
        }
        self.general.session_prefix = self.general.session_prefix.trim().to_string();
        if !self
            .general
            .session_prefix
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        {
            return Err(format!(
                "invalid session_prefix `{}`: use letters, digits, - and _",
                display_safe(&self.general.session_prefix, false)
            ));
        }
        if !self.general.return_key.is_empty()
            && (self.general.return_key.contains(char::is_whitespace)
                || self.general.return_key.contains('"')
                || self.general.return_key.contains('\''))
        {
            return Err(format!(
                "invalid tmux return_key `{}`: use a single key such as O",
                display_safe(&self.general.return_key, false)
            ));
        }
        Ok(())
    }

    /// A configured, enabled harness. A harness disabled in config is treated
    /// as absent everywhere: spawn, restart, `mx models` and `mx doctor`.
    pub fn harness(&self, name: &str) -> Option<&Harness> {
        self.harnesses.iter().find(|h| h.name == name && h.enabled)
    }

    /// Every harness a user can pick, in config order. The new-worker form
    /// cycles through this list; `harness_idx` indexes it.
    pub fn enabled_harnesses(&self) -> impl Iterator<Item = &Harness> {
        self.harnesses.iter().filter(|h| h.enabled)
    }
}

pub struct Vars<'a> {
    pub name: &'a str,
    pub task: &'a str,
    pub dir: &'a str,
    pub session: &'a str,
    pub orchestrator: &'a str,
    pub parent: &'a str,
    /// Project root, distinct from `dir` which is the worker's cwd.
    pub root: &'a str,
    pub brief: &'a str,
    /// Model requested at spawn, empty for the harness default. Consumed by
    /// `model_args` only; `{model}` in other templates stays literal so a
    /// task text can never leak the model name.
    pub model: &'a str,
    pub mcp_args: &'a [String],
    pub prime_session_file: &'a str,
    pub prime_session_id: &'a str,
    /// User home directory, for the `{home}` placeholder.
    pub home: &'a str,
    /// Effective uid, for the `{uid}` placeholder.
    pub uid: &'a str,
    /// `XDG_RUNTIME_DIR` (usually `/run/user/<uid>`), for the `{runtime}` placeholder; mask the sockets that live there with `{runtime}`.
    pub runtime: &'a str,
    /// Shared objective slug, empty when the worker belongs to no objective.
    /// `brief` is deterministic given vars+policy, so the file is read by the caller and the
    /// two halves are passed in here.
    pub objective: &'a str,
    /// The objective document, already truncated. Empty when absent.
    pub objective_text: &'a str,
}

#[cfg(test)]
mod tests;