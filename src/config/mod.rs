mod brief;
mod build;
pub(crate) mod instructions;
mod parse;
mod socket;
pub(crate) use socket::socket_for;
mod spec;
mod value;

pub(crate) use brief::{brief, default_config_text, orchestrator_instructions};
pub(crate) use build::expand;
pub(crate) use value::toml_string;

use self::parse::parse_file;
use self::spec::builtin_harnesses;
use crate::util::{
    display_safe, global_config_path, ignored_local_project_config_path, project_config_path,
};
use std::path::Path;

#[derive(Clone, Debug)]
pub(crate) struct Harness {
    pub name: String,
    pub label: String,
    pub command: String,
    pub args: Vec<String>,
    pub prompt: String,
    /// Arguments that receive the mx system brief via the {brief} placeholder.
    /// OMP leaves this empty: its `--append-system-prompt` would replace
    /// `.omp/APPEND_SYSTEM.md`, so it reads the same capability text from the
    /// project instructions block instead.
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
pub(crate) struct General {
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

#[derive(Clone, Debug, Default)]
pub(crate) struct Notifications {
    /// Shell command run when a worker reaches a finished status. Receives
    /// MX_WORKER_NAME, MX_WORKER_STATUS, MX_WORKER_DIR and MX_WORKER_REPORT.
    pub on_worker_finish: String,
}

#[derive(Clone, Debug)]
pub(crate) struct Config {
    pub general: General,
    pub notifications: Notifications,
    pub harnesses: Vec<Harness>,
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
struct NotificationsLayer {
    on_worker_finish: Option<String>,
}

#[derive(Clone, Debug, Default)]
struct Layer {
    general: GeneralLayer,
    notifications: NotificationsLayer,
    harnesses: Vec<HarnessLayer>,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            notifications: Notifications::default(),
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

/// Validate the placeholders of every template `expand` runs over one
/// harness: `command`, `args`, `prompt`, `brief_args`, `resume_args`
/// and `model_args`. `models_command` is an argv array executed
/// directly (never expanded) and `brief_extra` is appended to the
/// brief verbatim, so neither is a template and neither is checked.
fn validate_placeholder_templates(h: &Harness) -> Result<(), String> {
    build::validate_template_placeholders(&h.command, &h.name, "command")?;
    for template in h.args.iter().chain(h.brief_args.iter()).chain(h.resume_args.iter()) {
        // The field name in the error is informational only; naming the
        // exact list would need three near-identical loops for no extra
        // diagnostic value beyond the harness and placeholder.
        build::validate_template_placeholders(template, &h.name, "args/brief_args/resume_args")?;
    }
    build::validate_template_placeholders(&h.prompt, &h.name, "prompt")?;
    for template in &h.model_args {
        build::validate_template_placeholders(template, &h.name, "model_args")?;
    }
    Ok(())
}

/// Warn (once per process and path) when `<root>/.mx/config.toml`
/// exists but the shipped global default means it will not be loaded.
///
/// The warning is the visible half of CF-01: the paths are aligned on
/// the global store, and a leftover local file must never be mistaken
/// for the config in effect. Deduped because `Config::load` runs on
/// hot paths (the dashboard re-checks the orchestrator config) where
/// the same stderr line per load would flood the terminal and the log.
pub(crate) fn warn_if_local_config_ignored(project_root: &Path) {
    static WARNED: std::sync::Mutex<Option<std::path::PathBuf>> = std::sync::Mutex::new(None);
    let Some(ignored) = ignored_local_project_config_path(project_root) else {
        return;
    };
    {
        let mut warned = WARNED.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if warned.as_deref() == Some(ignored.as_path()) {
            return;
        }
        *warned = Some(ignored.clone());
    }
    crate::log::warning(
        "config",
        &format!(
            "{} exists but is ignored in global state mode (the shipped default): the project config in effect is {}; set MX_STATE_MODE=local to load the local file instead",
            display_safe(&ignored.display().to_string(), false),
            display_safe(
                &project_config_path(project_root).display().to_string(),
                false
            ),
        ),
    );
}

impl Config {
    pub(crate) fn load(project_root: &Path) -> Result<Config, String> {
        warn_if_local_config_ignored(project_root);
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
        // The merge happens before `normalize` so the default harness is
        // validated like any other.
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
        overlay(
            &mut self.notifications.on_worker_finish,
            layer.notifications.on_worker_finish,
        );
        for h in layer.harnesses {
            // Match like `harness::from_name`: case-insensitively, and through
            // the registry's declared aliases, so a layer naming `Claude` or
            // `free-pi` overlays the built-in it names instead of pushing a
            // ghost that inherits that built-in's driver in silence. The
            // parser preserves the written casing (custom names are display
            // data), so this merge is where a built-in identity is matched
            // without regard to case or alias.
            let canonical = crate::harness::from_name(&h.name).spec.name;
            if let Some(existing) = self.harnesses.iter_mut().find(|x| {
                x.name.eq_ignore_ascii_case(&h.name)
                    || (!canonical.is_empty() && x.name == canonical)
            }) {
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
            if !h.model_args.is_empty()
                && !h.model_args.iter().any(|a| a.contains("{model}"))
            {
                return Err(format!(
                    "harness `{}` has model_args without a {{model}} placeholder; the model would be silently dropped",
                    display_safe(&h.name, false)
                ));
            }
            // Validate every template `expand` will run over this
            // harness: an unknown placeholder is a typo that would
            // otherwise stay literal and fail late at spawn (CF-05).
            validate_placeholder_templates(h)?;
            // Older mx versions passed the brief to OMP through
            // --append-system-prompt, which masked .omp/APPEND_SYSTEM.md.
            // Migrate only that exact historical value; a custom vector stays.
            // The name is resolved through the registry, not compared to the
            // literal "omp": a configured `[harnesses.OMP]` or `omp-local` is
            // the same harness, and a case-sensitive compare left it writing the
            // old masked argument (audit harness F5).
            if crate::harness::from_name(&h.name).is_omp()
                && h.brief_args == ["--append-system-prompt".to_string(), "{brief}".to_string()]
            {
                h.brief_args.clear();
            }
        }
        // `default_harness` may name a built-in by one of its declared aliases
        // or in another case (`Free-Pi`); `harness()` resolves those, but the
        // check below and every label compare exact names, so rewrite the value
        // to the configured spelling once, here.
        let default_alias = crate::harness::from_name(&self.general.default_harness)
            .spec
            .name;
        if !default_alias.is_empty() {
            if let Some(name) = self
                .harnesses
                .iter()
                .find(|h| h.name == default_alias)
                .map(|h| h.name.clone())
            {
                self.general.default_harness = name;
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
            return Err(
                "session_prefix must not be empty: delete the key to use the default \"mx-\", or set a non-empty prefix using letters, digits, - and _"
                    .to_string(),
            );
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
        // `;` is tmux's command separator: even inside a key token such as
        // `C-;` the tmux command parser splits on it (probed on tmux 3.8:
        // a bare `;` key binds nothing, `C-;` reads as the unknown key
        // `C-`), so a config value carrying it could never reach `bind-key`
        // as the single key it names. Refuse it here like whitespace and
        // quotes; the tmux layer escapes `;` as `\;` as well, for callers
        // that bypass config loading.
        if !self.general.return_key.is_empty()
            && (self.general.return_key.contains(char::is_whitespace)
                || self.general.return_key.contains('"')
                || self.general.return_key.contains('\'')
                || self.general.return_key.contains(';'))
        {
            return Err(format!(
                "invalid tmux return_key `{}`: use a single key such as O",
                display_safe(&self.general.return_key, false)
            ));
        }
        Ok(())
    }

    /// A configured, enabled harness, resolved the way the registry resolves a
    /// name: a configured entry whose name matches (case-insensitively) first,
    /// then the built-in a declared alias names, so `--harness free-pi`,
    /// `mx models open-code` and `default_harness = "Free-Pi"` reach the entry
    /// `mx install free-pi` already accepts. A custom entry keeps its own
    /// identity: `[harnesses.codex_fast]` is not collapsed into `codex`. A
    /// harness disabled in config is treated as absent everywhere: spawn,
    /// restart, `mx models` and `mx doctor`.
    pub(crate) fn harness(&self, name: &str) -> Option<&Harness> {
        let canonical = crate::harness::from_name(name).spec.name;
        self.harnesses
            .iter()
            .find(|h| h.name.eq_ignore_ascii_case(name))
            .or_else(|| {
                if canonical.is_empty() {
                    None
                } else {
                    self.harnesses.iter().find(|h| h.name == canonical)
                }
            })
            .filter(|h| h.enabled)
    }

    /// Every harness a user can pick, in config order. The new-worker form
    /// cycles through this list; `harness_idx` indexes it.
    pub(crate) fn enabled_harnesses(&self) -> impl Iterator<Item = &Harness> {
        self.harnesses.iter().filter(|h| h.enabled)
    }
}

pub(crate) struct Vars<'a> {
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
    /// Session-scoped arguments the spawn plan contributes (`--profile` for
    /// Codex, `--session-dir` for OMP): placed before the brief and the
    /// prompt, never inside the harness's configured `args`.
    pub plan_args: &'a [String],
    /// User home directory, for the `{home}` placeholder.
    pub home: &'a str,
    /// Effective uid, for the `{uid}` placeholder.
    pub uid: &'a str,
    /// `XDG_RUNTIME_DIR` (usually `/run/user/<uid>`), for the `{runtime}` placeholder; mask the sockets that live there with `{runtime}`.
    pub runtime: &'a str,
    /// Shared objective slug, empty when the worker belongs to no objective.
    /// `brief` is deterministic given vars, so the file is read by the caller and the
    /// two halves are passed in here.
    pub objective: &'a str,
    /// The objective document, already truncated. Empty when absent.
    /// Expanded by the `{objective_text}` placeholder in harness
    /// templates (single pass: braces inside the document stay literal).
    pub objective_text: &'a str,
}

#[cfg(test)]
mod tests;
