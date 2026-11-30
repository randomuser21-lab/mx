use crate::util::{display_safe, global_config_path, project_config_path, shell_quote};
use std::fs;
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
    /// Sandbox profile applied when `--sandbox` is omitted. Empty means none.
    pub default_sandbox: String,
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

/// How a sandbox reaches the network.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NetworkMode {
    /// Keep the host network namespace, as `network = true` always did.
    #[default]
    Shared,
    /// Own network namespace with no route out, as `network = false` did.
    Isolated,
    /// Own network namespace connected through a per-sandbox filter that
    /// allows TCP:443 to the resolved addresses in `allow_domains`.
    Filtered,
}

impl NetworkMode {
    pub fn is_isolated(self) -> bool {
        matches!(self, NetworkMode::Isolated)
    }

    pub fn is_filtered(self) -> bool {
        matches!(self, NetworkMode::Filtered)
    }
}

#[derive(Clone, Debug)]
pub struct Sandbox {
    pub name: String,
    /// Wrapper binary, normally `bwrap`.
    pub command: String,
    /// Paths mounted read-only. `["/"]` gives the harness the whole system
    /// while everything else stays read-only.
    pub read_only: Vec<String>,
    /// Paths mounted read-write. `{dir}`, `{root}`, `{home}`, `{session}` and
    /// `{name}` are expanded.
    pub writable: Vec<String>,
    /// `true`, `false` or `"filtered"`; see [`NetworkMode`].
    pub network: NetworkMode,
    /// Host names allowed outbound when `network = "filtered"`. The filter is
    /// IP + TCP:443, so these are resolved when the worker starts.
    pub allow_domains: Vec<String>,
    /// Host TCP ports this worker may reach through a per-worker bridge socket.
    ///
    /// A sandbox with `network = false` gets its own network namespace, and a
    /// new namespace has its own loopback: a provider that answers on
    /// `127.0.0.1:8080` is unreachable from inside, so the harness idles
    /// forever on "connection refused". Each declared port gets a unix socket
    /// that `sandbox::wrap` binds and `mx sandbox bridge-in`/`bridge-out`
    /// relay to the host's port. Empty (the default) means no hole.
    ///
    /// Only meaningful on a profile that isolates the network: with
    /// `network = true` the worker already reaches the host loopback, and a
    /// second listener on the same port would fight the real one.
    pub loopback: Vec<u16>,
    /// Mount `bwrap`'s private `/dev` and a fresh `/proc` (default `true`).
    /// Turning it off is only for wrappers that are not bubblewrap.
    pub devices: bool,
    /// Give the sandbox its own user namespace and forbid nested ones
    /// (`--unshare-user --disable-userns`). A sandboxed process can otherwise
    /// create a user namespace inside the sandbox, where its capabilities
    /// apply to the sandbox's own namespaces, and escape through them.
    pub unshare_user: bool,
    /// Unshare the cgroup namespace (`--unshare-cgroup-try`). Ignored by a
    /// wrapper that does not know the flag.
    pub unshare_cgroup: bool,
    /// Mask the host sockets that hand out privileges: the systemd/D-Bus user
    /// bus (which runs commands on the host through `systemd-run --user`) and
    /// container daemons such as Docker. On by default.
    pub mask_sockets: bool,
    /// Keep `.git/config`, `.git/hooks` and the environment files inside the
    /// writable directories read-only, so a worker cannot graft a hook or a
    /// config onto the next command the user runs on the host. On by default.
    pub protect_repo: bool,
    /// Cap the worker's resident memory through cgroup v2 `memory.max`, in
    /// mebibytes. `None` (the default) leaves the worker unlimited. The limit
    /// is best effort: a host without a writable cgroup v2 hierarchy logs a
    /// warning and runs the worker unlimited rather than failing the spawn.
    pub memory_mb: Option<u64>,
    /// Extra wrapper arguments, appended after the generated mounts.
    pub extra_args: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct Config {
    pub general: General,
    pub harnesses: Vec<Harness>,
    pub sandboxes: Vec<Sandbox>,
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
    default_sandbox: Option<String>,
    turn_retry_max: Option<u32>,
    turn_retry_backoff_ms: Option<u64>,
    idle_timeout_secs: Option<u64>,
    default_approve: Option<bool>,
    approve_timeout_secs: Option<u64>,
}

#[derive(Clone, Debug, Default)]
struct SandboxLayer {
    name: String,
    command: Option<String>,
    read_only: Option<Vec<String>>,
    writable: Option<Vec<String>>,
    network: Option<NetworkMode>,
    allow_domains: Option<Vec<String>>,
    loopback: Option<Vec<u16>>,
    devices: Option<bool>,
    unshare_user: Option<bool>,
    unshare_cgroup: Option<bool>,
    mask_sockets: Option<bool>,
    protect_repo: Option<bool>,
    memory_mb: Option<u64>,
    extra_args: Option<Vec<String>>,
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
struct Layer {
    general: GeneralLayer,
    harnesses: Vec<HarnessLayer>,
    sandboxes: Vec<SandboxLayer>,
}


/// One built-in harness as the binary ships it, before any user overlay. Every
/// field is a `&'static str` (or a slice of them) so the table lives in the
/// binary's read-only data: a load copies only the fields it needs into owned
/// `String`/`Vec` values, instead of allocating the whole table afresh.
struct HarnessSpec {
    name: &'static str,
    label: &'static str,
    command: &'static str,
    args: &'static [&'static str],
    prompt: &'static str,
    brief_args: &'static [&'static str],
    resume_args: &'static [&'static str],
    model_args: &'static [&'static str],
    models: &'static [&'static str],
    models_command: &'static [&'static str],
    models_json_key: &'static str,
    models_column: usize,
    models_skip_lines: usize,
    enabled: bool,
}

/// The built-in harness table. The per-harness comments explain the argv and
/// flags each driver launches with; they are the contract the tests pin.
///
/// `enabled` is a *policy* switch, not a detection result: it stays true for
/// every harness this build knows how to drive, so a machine that installs one
/// later needs no config edit. Whether a harness is actually present is
/// reported by `mx doctor` (it probes PATH and the login store) and enforced
/// at spawn. On the machine this table was last verified against, `claude`,
/// `codex`, `fx` and `jcode` are NOT installed; they are marked in
/// place below and must not be flipped to `enabled: false` here, because
/// `default_harness` defaults to `claude` and `Config::normalize` rejects a
/// disabled default harness.
static BUILTIN_HARNESSES: &[HarnessSpec] = &[
    HarnessSpec {
        name: "claude",
        label: "Claude Code",
        command: "claude",
        // NOT installed on this machine (no `claude` on PATH): `mx doctor`
        // reports it missing. enabled stays true; see the table comment.
        args: &[],
        prompt: "{task}",
        // Claude's documented aliases, newest first.
        brief_args: &["--append-system-prompt", "{brief}"],
        resume_args: &[],
        model_args: &["--model", "{model}"],
        models: &["sonnet", "opus", "haiku"],
        models_command: &[],
        models_json_key: "",
        models_column: 0,
        models_skip_lines: 0,
        enabled: true,
    },
    HarnessSpec {
        name: "codex",
        label: "Codex",
        command: "codex",
        // NOT installed on this machine (no `codex` on PATH): `mx doctor`
        // reports it missing. enabled stays true; see the table comment.
        // A worker must run unattended, and it must keep its scrollback: Codex's
        // alternate screen leaves the tmux history empty, which blinds `mx worker
        // capture`, `read_worker` and the wait heuristic.
        args: &["-a", "never", "-s", "workspace-write", "--no-alt-screen"],
        prompt: "{task}",
        // A worker launched by mx needs the brief in its own argv: the installed
        // config is shared, while the brief names the worker and the project.
        // --no-daemon makes the -c explicit so Codex does not warn about
        // embedded mode.
        brief_args: &["-c", "developer_instructions={brief}"],
        resume_args: &[],
        // Codex takes -m/--model on the command line; it lists no models itself,
        // so none are shipped here.
        model_args: &["--model", "{model}"],
        models: &[],
        models_command: &[],
        models_json_key: "",
        models_column: 0,
        models_skip_lines: 0,
        enabled: true,
    },
    HarnessSpec {
        name: "pi",
        label: "Pi",
        command: "pi",
        args: &[],
        prompt: "{task}",
        brief_args: &["--append-system-prompt", "{brief}"],
        resume_args: &[],
        // pi 1.7.0 documents `--model <pattern>` (provider/id, globs, fuzzy)
        // and parses it before it validates the value, so the flag is real.
        model_args: &["--model", "{model}"],
        models: &[],
        // `pi --list-models` prints the same fixed-width table as unharnessed:
        // `provider  model  context  max-out  thinking  images` plus one header
        // row, so the model id is column 2 after one skipped line.
        models_command: &["pi", "--list-models"],
        models_json_key: "",
        models_column: 2,
        models_skip_lines: 1,
        enabled: true,
    },
    HarnessSpec {
        name: "prime",
        label: "Prime Agent",
        command: "prime-agent",
        // NOT installed on this machine as `prime` (doctor probes the
        // `prime-agent` daemon): enabled stays true; see the table comment.
        args: &[],
        prompt: "{task}",
        brief_args: &["--append-system-prompt", "{brief}"],
        resume_args: &["--resume", "{prime_session_file}"],
        model_args: &[],
        models: &[],
        models_command: &[],
        models_json_key: "",
        models_column: 0,
        models_skip_lines: 0,
        enabled: true,
    },
    HarnessSpec {
        name: "omp",
        label: "OMP",
        command: "omp",
        args: &[],
        prompt: "{task}",
        // OMP's --append-system-prompt replaces .omp/APPEND_SYSTEM.md instead of
        // adding to it. Its extension receives the brief through MX_BRIEF.
        brief_args: &[],
        resume_args: &[],
        // OMP takes `--model=<value>` (fuzzy names, or provider/name) and prints
        // its catalog as JSON.
        model_args: &["--model={model}"],
        models: &[],
        models_command: &["omp", "models", "--json"],
        models_json_key: "selector",
        models_column: 0,
        models_skip_lines: 0,
        enabled: true,
    },
    HarnessSpec {
        name: "freepi",
        label: "free-pi",
        // npx keeps the harness on the published CLI, which is what the user
        // asked for; the pinned `--continue` resume flag is the one free-pi
        // itself documents.
        command: "npx",
        args: &["-y", "free-pi-cli@latest"],
        // free-pi's own parser refuses a positional prompt, so mx types the task
        // into its TUI after the pane paints.
        prompt: "",
        brief_args: &[],
        resume_args: &["--continue"],
        model_args: &[],
        models: &[],
        models_command: &[],
        models_json_key: "",
        models_column: 0,
        models_skip_lines: 0,
        enabled: true,
    },
    HarnessSpec {
        name: "freebuff",
        label: "Freebuff",
        command: "freebuff",
        // Without this freebuff stops on a trust prompt for the project's
        // `.agents` files and its MCP server list.
        args: &["--trust-agents"],
        // Same as free-pi: the positional argument only accepts `login` or
        // `doctor`.
        prompt: "",
        brief_args: &[],
        resume_args: &["--continue"],
        model_args: &[],
        models: &[],
        models_command: &[],
        models_json_key: "",
        models_column: 0,
        models_skip_lines: 0,
        enabled: true,
    },
    HarnessSpec {
        name: "fx",
        label: "fx",
        command: "fx",
        // NOT installed on this machine (no `fx` on PATH): `mx doctor`
        // reports it missing. enabled stays true; see the table comment.
        args: &[],
        // `fx "<prompt>"` starts an interactive session with a first prompt;
        // `fx ask` is the one-shot command a worker must not use, since it exits
        // after one message.
        prompt: "{task}",
        // fx has no system-prompt flag: its project context comes from AGENTS.md
        // like the other file-reading harnesses.
        brief_args: &[],
        // `-c/--continue` resumes the remembered *workspace* session, which
        // several workers in one project would share. A restart therefore
        // launches a fresh session and hands the task over again.
        resume_args: &[],
        model_args: &["--model", "{model}"],
        models: &[],
        // `fx models` prints a header plus ` - name` lines; the JSON form
        // carries the catalog as one `ids` array, which `models_json_key`
        // collects in order.
        models_command: &["fx", "models", "--json"],
        models_json_key: "ids",
        models_column: 0,
        models_skip_lines: 0,
        enabled: true,
    },
    HarnessSpec {
        name: "jcode",
        label: "Jcode",
        command: "jcode",
        // NOT installed on this machine (no `jcode` on PATH): `mx doctor`
        // reports it missing. enabled stays true; see the table comment.
        args: &[],
        // jcode has no positional prompt: `jcode run` exits after one message,
        // which ends the worker. mx types the task into the TUI instead.
        prompt: "",
        brief_args: &[],
        // `--resume [ID]` lists sessions when the id is omitted, so it cannot be
        // a restart flag. A restart starts a fresh client and re-types the task;
        // the per-worker daemon socket in the spawn plan keeps that client's
        // identity.
        resume_args: &[],
        model_args: &["--model", "{model}"],
        models: &[],
        models_command: &["jcode", "model", "list"],
        models_json_key: "",
        models_column: 0,
        models_skip_lines: 0,
        enabled: true,
    },
    HarnessSpec {
        name: "opencode",
        label: "OpenCode",
        command: "opencode",
        // OpenCode 2.4.2's TUI takes the first free argument as the directory
        // to start in, so the task rides in `--prompt` instead of being typed
        // into the composer. `--session ses_<name>` creates the session on the
        // first launch and continues it on a restart: the id is stable per
        // worker, so a restart resumes the same conversation and re-sends the
        // task from these args (resume_args stays empty).
        args: &["--prompt", "{task}", "--session", "ses_{session}"],
        prompt: "",
        // The TUI has no system-prompt flag, so the brief reaches the model
        // through the project AGENTS.md that the spawn writes.
        brief_args: &[],
        // The session is continued by `--session` in `args`, so no resume flag
        // is needed and the task is re-sent from `args` on a restart.
        resume_args: &[],
        // The bare `opencode` TUI has no --model flag (verified on 2.4.2:
        // `opencode --model x/y` prints the usage and exits 1); only
        // `opencode run` accepts it, and that subcommand exits after one
        // answer, so it cannot host a worker. Empty model_args makes
        // `--model` a clean refusal instead of a pane that dies at launch;
        // `opencode models` still feeds `mx models opencode`.
        model_args: &[],
        models: &[],
        models_command: &["opencode", "models"],
        models_json_key: "",
        models_column: 0,
        models_skip_lines: 0,
        enabled: true,
    },
    HarnessSpec {
        name: "unharnessed",
        label: "Unharnessed",
        command: "unharnessed",
        args: &[],
        // `unharnessed "<prompt>"` starts an interactive session with a first
        // message, so the task rides in argv.
        prompt: "{task}",
        // The brief reaches the model through --append-system-prompt; the project
        // AGENTS.md is also discovered, but the mx instructions are
        // session-specific.
        brief_args: &["--append-system-prompt", "{brief}"],
        // A restart resumes this worker's own session directory (set by the
        // driver's spawn plan) with --continue, which replaces the task prompt
        // so it is not sent twice.
        resume_args: &["--continue"],
        model_args: &["--model", "{model}"],
        models: &[],
        // `unharnessed model list` prints a fixed-width table (provider, model,
        // context, ...) with a header row: the model name is the second column,
        // after that header.
        models_command: &["unharnessed", "model", "list"],
        models_json_key: "",
        models_column: 2,
        models_skip_lines: 1,
        enabled: true,
    },
];

/// Build the owned default harness table from the static specs. Empty fields
/// stay allocation-free (`String::new()`/`Vec::new()`); only the non-empty
/// fields copy, and an overlay replaces them later.
fn builtin_harnesses() -> Vec<Harness> {
    BUILTIN_HARNESSES
        .iter()
        .map(|s| Harness {
            name: s.name.to_string(),
            label: s.label.to_string(),
            command: s.command.to_string(),
            args: s.args.iter().map(|a| a.to_string()).collect(),
            prompt: s.prompt.to_string(),
            brief_args: s.brief_args.iter().map(|a| a.to_string()).collect(),
            resume_args: s.resume_args.iter().map(|a| a.to_string()).collect(),
            model_args: s.model_args.iter().map(|a| a.to_string()).collect(),
            models: s.models.iter().map(|m| m.to_string()).collect(),
            models_command: s.models_command.iter().map(|c| c.to_string()).collect(),
            models_json_key: s.models_json_key.to_string(),
            models_column: s.models_column,
            models_skip_lines: s.models_skip_lines,
            enabled: s.enabled,
        })
        .collect()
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
                default_sandbox: String::new(),
                turn_retry_max: 3,
                turn_retry_backoff_ms: 1000,
                idle_timeout_secs: 0,
                default_approve: false,
                approve_timeout_secs: 0,
            },
            harnesses: builtin_harnesses(),
            sandboxes: Vec::new(),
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
        overlay(&mut g.default_sandbox, layer.general.default_sandbox);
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
        for s in layer.sandboxes {
            if let Some(existing) = self.sandboxes.iter_mut().find(|x| x.name == s.name) {
                overlay(&mut existing.command, s.command);
                overlay(&mut existing.read_only, s.read_only);
                overlay(&mut existing.writable, s.writable);
                overlay(&mut existing.network, s.network);
                overlay(&mut existing.allow_domains, s.allow_domains);
                overlay(&mut existing.loopback, s.loopback);
                overlay(&mut existing.devices, s.devices);
                overlay(&mut existing.unshare_user, s.unshare_user);
                overlay(&mut existing.unshare_cgroup, s.unshare_cgroup);
                overlay(&mut existing.mask_sockets, s.mask_sockets);
                overlay(&mut existing.protect_repo, s.protect_repo);
                // `memory_mb` is itself optional, so the generic `overlay`
                // (which layers a present value over a default) does not fit:
                // a layer that omits it must keep the existing cap.
                if s.memory_mb.is_some() {
                    existing.memory_mb = s.memory_mb;
                }
                overlay(&mut existing.extra_args, s.extra_args);
            } else {
                self.sandboxes.push(Sandbox {
                    command: s.command.unwrap_or_else(|| "bwrap".to_string()),
                    name: s.name,
                    read_only: s.read_only.unwrap_or_else(|| vec!["/".to_string()]),
                    writable: s.writable.unwrap_or_default(),
                    network: s.network.unwrap_or_default(),
                    allow_domains: s.allow_domains.unwrap_or_default(),
                    loopback: s.loopback.unwrap_or_default(),
                    devices: s.devices.unwrap_or(true),
                    unshare_user: s.unshare_user.unwrap_or(false),
                    unshare_cgroup: s.unshare_cgroup.unwrap_or(false),
                    mask_sockets: s.mask_sockets.unwrap_or(true),
                    protect_repo: s.protect_repo.unwrap_or(true),
                    memory_mb: s.memory_mb,
                    extra_args: s.extra_args.unwrap_or_default(),
                });
            }
        }
    }

    fn normalize(&mut self) -> Result<(), String> {
        if self.harnesses.is_empty() {
            return Err("no harness is configured".to_string());
        }
        for s in &self.sandboxes {
            if s.name.trim().is_empty() {
                return Err("a sandbox has an empty name".to_string());
            }
            if s.command.trim().is_empty() {
                return Err(format!(
                    "sandbox `{}` has an empty command",
                    display_safe(&s.name, false)
                ));
            }
            if s.read_only.is_empty() {
                return Err(format!(
                    "sandbox `{}` needs at least one read-only path (usually \"/\")",
                    display_safe(&s.name, false)
                ));
            }
            if !s.allow_domains.is_empty() && !s.network.is_filtered() {
                return Err(format!(
                    "sandbox `{}` has allow_domains but network is not \"filtered\"",
                    display_safe(&s.name, false)
                ));
            }
        }
        if !self.general.default_sandbox.trim().is_empty()
            && self.sandbox(self.general.default_sandbox.trim()).is_none()
        {
            return Err(format!(
                "default_sandbox `{}` is not configured (available: {})",
                display_safe(&self.general.default_sandbox, false),
                self.sandboxes
                    .iter()
                    .map(|s| display_safe(&s.name, false))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        self.general.default_sandbox = self.general.default_sandbox.trim().to_string();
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

    /// Every harness a user can pick, in config order.
    pub fn enabled_harnesses(&self) -> impl Iterator<Item = &Harness> {
        self.harnesses.iter().filter(|h| h.enabled)
    }

    /// The new-worker form cycles through this list; `harness_idx` indexes it.
    pub fn pickable_harnesses(&self) -> Vec<&Harness> {
        self.enabled_harnesses().collect()
    }

    pub fn sandbox(&self, name: &str) -> Option<&Sandbox> {
        self.sandboxes.iter().find(|s| s.name == name)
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
    /// User home directory, so sandbox profiles can use `{home}`.
    pub home: &'a str,
    /// Effective uid, so sandbox profiles can use `{uid}`.
    pub uid: &'a str,
    /// `XDG_RUNTIME_DIR` (usually `/run/user/<uid>`), so sandbox profiles can
    /// mask the sockets that live there with `{runtime}`.
    pub runtime: &'a str,
    /// Shared objective slug, empty when the worker belongs to no objective.
    /// `brief` is a pure function, so the file is read by the caller and the
    /// two halves are passed in here.
    pub objective: &'a str,
    /// The objective document, already truncated. Empty when absent.
    pub objective_text: &'a str,
}

pub fn expand(template: &str, vars: &Vars) -> String {
    expand_inner(template, vars, false)
}

/// Expand a `model_args` template. Only this call site may see `{model}`.
fn expand_model(template: &str, vars: &Vars) -> String {
    expand_inner(template, vars, true)
}

fn expand_inner(template: &str, vars: &Vars, with_model: bool) -> String {
    // Single pass: values are never rescanned for placeholders. A task such as
    // "document {dir}" must stay literal instead of turning into a path.
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let Some(end) = after.find('}') else {
            out.push_str(&rest[start..]);
            return out;
        };
        let key = &after[..end];
        let value = match key {
            "name" => Some(vars.name),
            "task" => Some(vars.task),
            "dir" => Some(vars.dir),
            "root" => Some(vars.root),
            "session" => Some(vars.session),
            "orchestrator" => Some(vars.orchestrator),
            "parent" => Some(vars.parent),
            "brief" => Some(vars.brief),
            "model" if with_model => Some(vars.model),
            "prime_session_file" => Some(vars.prime_session_file),
            "prime_session_id" => Some(vars.prime_session_id),
            "home" => Some(vars.home),
            "uid" => Some(vars.uid),
            "runtime" => Some(vars.runtime),
            "objective" => Some(vars.objective),
            _ => None,
        };
        match value {
            Some(v) => out.push_str(v),
            None => out.push_str(&rest[start..start + end + 2]),
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    out
}

impl Harness {
    /// The executable prefix plus arguments, ready for a POSIX shell.
    pub fn build_command(&self, vars: &Vars) -> String {
        self.build(vars, false)
    }

    /// Build a resume command: `resume_args` replaces the task prompt while
    /// the harness args, MCP arguments and brief stay in place.
    pub fn build_resume_command(&self, vars: &Vars) -> String {
        self.build(vars, true)
    }

    fn build(&self, vars: &Vars, resume: bool) -> String {
        // Assemble into one pre-sized buffer and append a separating space only
        // between parts, so the command is built once instead of a `Vec` plus a
        // final `join` copy. `shell_quote` never returns an empty string (an
        // empty value quotes to `''`), so the buffer is non-empty after the
        // first part and the leading-space test stays correct.
        let mut out = String::new();
        macro_rules! part {
            ($quoted:expr) => {{
                if !out.is_empty() {
                    out.push(' ');
                }
                out.push_str(&$quoted);
            }};
        }
        // `command` is one executable, not a shell snippet. Quoting it keeps
        // paths like "/opt/My Tools/claude" working.
        part!(shell_quote(&expand(self.command.trim(), vars)));
        for arg in &self.args {
            part!(shell_quote(&expand(arg, vars)));
        }
        // Model flags sit with the harness args, before the injected MCP
        // arguments and the prompt: every documented CLI parses its own
        // options up to the first positional, and OMP stops at the message.
        if !vars.model.trim().is_empty() {
            for arg in &self.model_args {
                part!(shell_quote(&expand_model(arg, vars)));
            }
        }
        for arg in vars.mcp_args {
            part!(shell_quote(arg));
        }
        // A blank brief means the user disabled it: do not inject an empty
        // --append-system-prompt or a literal {brief} placeholder.
        if !vars.brief.trim().is_empty() {
            for arg in &self.brief_args {
                // The common `"{brief}"` template expands to the brief verbatim;
                // quote it straight from `vars.brief` and skip the intermediate
                // `expand` copy of a multi-kilobyte brief.
                if arg == "{brief}" {
                    part!(shell_quote(vars.brief));
                } else {
                    part!(shell_quote(&expand(arg, vars)));
                }
            }
        }
        if resume {
            for arg in &self.resume_args {
                part!(shell_quote(&expand(arg, vars)));
            }
        } else {
            let prompt = expand(&self.prompt, vars);
            if !prompt.trim().is_empty() {
                part!(shell_quote(&prompt));
            }
        }
        out
    }
}

fn parse_file(path: &Path) -> Result<Layer, String> {
    let content = fs::read_to_string(path).map_err(|e| {
        format!(
            "cannot read {}: {}",
            display_safe(&path.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })?;
    parse(&content).map_err(|e| {
        format!(
            "{}: {}",
            display_safe(&path.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })
}

fn parse(content: &str) -> Result<Layer, String> {
    let mut layer = Layer::default();
    let mut section = Section::Root;
    let mut pending: Option<(usize, String)> = None;
    for (idx, raw) in content.lines().enumerate() {
        let line_no = idx + 1;
        // One pass over the line: strip a trailing comment and find the first
        // unquoted `=` while borrowing, so the common case allocates nothing.
        let (line, assignment) = split_line(raw);
        if line.is_empty() {
            continue;
        }
        if let Some((start_line, mut joined)) = pending.take() {
            joined.push(' ');
            joined.push_str(&line);
            if bracket_depth(&joined) > 0 {
                pending = Some((start_line, joined));
            } else {
                let (_, assignment) = split_line(&joined);
                let (key, value) = assignment
                    .ok_or_else(|| format!("line {}: expected key = value", start_line))?;
                apply_value(&mut layer, &section, key, value, start_line)?;
            }
            continue;
        }
        if line.starts_with('[') {
            // The header ends at the first `]` outside a quoted name; text after
            // it is ignored, so `[general] junk` is a valid section header.
            let end = section_end(&line)
                .ok_or_else(|| format!("line {}: unterminated section", line_no))?;
            let inner = line[1..end].trim();
            if inner == "general" {
                section = Section::General;
            } else if let Some(name) = inner.strip_prefix("harnesses.") {
                let name = unquote(name.trim()).map_err(|e| format!("line {}: {}", line_no, e))?;
                if name.is_empty() {
                    return Err(format!("line {}: empty harness name", line_no));
                }
                if !layer.harnesses.iter().any(|h| h.name == name) {
                    layer.harnesses.push(HarnessLayer {
                        name: name.clone(),
                        ..HarnessLayer::default()
                    });
                }
                section = Section::Harness(name);
            } else if let Some(name) = inner.strip_prefix("sandboxes.") {
                let name = unquote(name.trim()).map_err(|e| format!("line {}: {}", line_no, e))?;
                if name.is_empty() {
                    return Err(format!("line {}: empty sandbox name", line_no));
                }
                if !layer.sandboxes.iter().any(|s| s.name == name) {
                    layer.sandboxes.push(SandboxLayer {
                        name: name.clone(),
                        ..SandboxLayer::default()
                    });
                }
                section = Section::Sandbox(name);
            } else {
                section = Section::Ignored;
            }
            continue;
        }
        let (key, value) = assignment
            .ok_or_else(|| format!("line {}: expected key = value", line_no))?;
        if value.trim_start().starts_with('[') && bracket_depth(value) > 0 {
            // The only allocation left on this path: a multi-line array joins
            // its lines into one buffer until the brackets balance.
            pending = Some((line_no, line.to_string()));
            continue;
        }
        apply_value(&mut layer, &section, key, value, line_no)?;
    }
    if let Some((line_no, _)) = pending {
        return Err(format!("line {}: unterminated array", line_no));
    }
    Ok(layer)
}

/// Byte index of the `]` that closes a `[section]` header, ignoring a `]` that
/// sits inside a quoted name. Text after the closing bracket is not part of the
/// header.
fn section_end(line: &str) -> Option<usize> {
    let mut quoted = false;
    for (idx, c) in line.char_indices() {
        match c {
            '"' => quoted = !quoted,
            ']' if !quoted => return Some(idx),
            _ => {}
        }
    }
    None
}

fn apply_value(
    layer: &mut Layer,
    section: &Section,
    raw_key: &str,
    value: &str,
    line_no: usize,
) -> Result<(), String> {
    let key = unquote(raw_key.trim()).map_err(|e| format!("line {}: {}", line_no, e))?;
    // Each helper parses `value` and tags any error with its line, so the match
    // arms below read as `field = Some(kind(value)?)` without repeating the
    // `map_err` boilerplate.
    let string = |v: &str| parse_string(v).map_err(|e| format!("line {}: {}", line_no, e));
    let boolean = |v: &str| parse_bool(v).map_err(|e| format!("line {}: {}", line_no, e));
    let array = |v: &str| parse_array(v).map_err(|e| format!("line {}: {}", line_no, e));
    let column = |v: &str| {
        v.trim().parse::<usize>().map_err(|e| {
            format!(
                "line {}: models_column and models_skip_lines must be non-negative whole numbers (models_column is 1-based, 0 = off): {}",
                line_no, e
            )
        })
    };
    let network = |v: &str| parse_network(v).map_err(|e| format!("line {}: {}", line_no, e));
    match section {
        Section::General => {
            let g = &mut layer.general;
            match key.as_str() {
                "default_harness" => g.default_harness = Some(string(value)?),
                "return_key" => g.return_key = Some(string(value)?),
                "status_hint" => g.status_hint = Some(boolean(value)?),
                "session_prefix" => g.session_prefix = Some(string(value)?),
                "orchestrator_session" => g.orchestrator_session = Some(string(value)?),
                "socket" => g.socket = Some(string(value)?),
                "brief" => g.brief = Some(boolean(value)?),
                "brief_extra" => g.brief_extra = Some(string(value)?),
                "max_depth" => {
                    g.max_depth = Some(
                        value
                            .trim()
                            .parse()
                            .map_err(|_| format!("line {}: max_depth must be a number", line_no))?,
                    )
                }
                "restore_on_start" => g.restore_on_start = Some(boolean(value)?),
                "default_sandbox" => g.default_sandbox = Some(string(value)?),
                "turn_retry_max" => {
                    g.turn_retry_max = Some(
                        value
                            .trim()
                            .parse()
                            .map_err(|_| format!("line {}: turn_retry_max must be a number", line_no))?,
                    )
                }
                "turn_retry_backoff_ms" => {
                    g.turn_retry_backoff_ms = Some(
                        value
                            .trim()
                            .parse()
                            .map_err(|_| format!("line {}: turn_retry_backoff_ms must be a number", line_no))?,
                    )
                }
                "idle_timeout_secs" => {
                    g.idle_timeout_secs = Some(
                        value
                            .trim()
                            .parse()
                            .map_err(|_| format!("line {}: idle_timeout_secs must be a number", line_no))?,
                    )
                }
                "default_approve" => g.default_approve = Some(boolean(value)?),
                "approve_timeout_secs" => {
                    g.approve_timeout_secs = Some(
                        value
                            .trim()
                            .parse()
                            .map_err(|_| format!("line {}: approve_timeout_secs must be a number", line_no))?,
                    )
                }
                other => {
                    return Err(format!(
                        "line {}: unknown key `{}` in [general] (known: default_harness, return_key, status_hint, session_prefix, orchestrator_session, socket, brief, brief_extra, max_depth, restore_on_start, default_sandbox, turn_retry_max, turn_retry_backoff_ms, idle_timeout_secs, default_approve, approve_timeout_secs)",
                        line_no, display_safe(other, false)
                    ))
                }
            }
        }
        Section::Sandbox(name) => {
            let s = layer
                .sandboxes
                .iter_mut()
                .find(|s| &s.name == name)
                .expect("sandbox section exists");
            match key.as_str() {
                "command" => s.command = Some(string(value)?),
                "read_only" => s.read_only = Some(array(value)?),
                "writable" => s.writable = Some(array(value)?),
                "network" => s.network = Some(network(value)?),
                "allow_domains" => {
                    let domains = array(value)?;
                    // A typo in a host name must fail here, with its line,
                    // rather than producing a filter that allows nothing.
                    for domain in &domains {
                        validate_domain(domain)
                            .map_err(|e| format!("line {}: {}", line_no, e))?;
                    }
                    s.allow_domains = Some(domains);
                }
                "loopback" => {
                    let values = array(value)?;
                    let mut ports = Vec::with_capacity(values.len());
                    for raw in &values {
                        // A port list is never placeholder-expanded: it is not
                        // a path, and `{dir}` is not a port.
                        ports.push(parse_port(raw).map_err(|e| {
                            format!("{} in sandbox `{}`", e, display_safe(name, false))
                        })?);
                    }
                    s.loopback = Some(ports);
                }
                "devices" => s.devices = Some(boolean(value)?),
                "unshare_user" => s.unshare_user = Some(boolean(value)?),
                "unshare_cgroup" => s.unshare_cgroup = Some(boolean(value)?),
                "mask_sockets" => s.mask_sockets = Some(boolean(value)?),
                "protect_repo" => s.protect_repo = Some(boolean(value)?),
                "memory_mb" => {
                    let mb = value
                        .trim()
                        .parse::<u64>()
                        .map_err(|_| format!("line {}: memory_mb must be a whole number of mebibytes", line_no))?;
                    if mb == 0 {
                        return Err(format!(
                            "line {}: memory_mb must be at least 1 (0 would deny all memory)",
                            line_no
                        ));
                    }
                    s.memory_mb = Some(mb);
                }
                "extra_args" => s.extra_args = Some(array(value)?),
                other => {
                    return Err(format!(
                        "line {}: unknown key `{}` in sandbox `{}` (known: command, read_only, writable, network, allow_domains, loopback, devices, unshare_user, unshare_cgroup, mask_sockets, protect_repo, memory_mb, extra_args)",
                        line_no, display_safe(other, false), display_safe(name, false)
                    ))
                }
            }
        }
        Section::Harness(name) => {
            let h = layer
                .harnesses
                .iter_mut()
                .find(|h| &h.name == name)
                .expect("harness section exists");
            match key.as_str() {
                "label" => h.label = Some(string(value)?),
                "command" => h.command = Some(string(value)?),
                "args" => h.args = Some(array(value)?),
                "prompt" => h.prompt = Some(string(value)?),
                "brief_args" => h.brief_args = Some(array(value)?),
                "resume_args" => h.resume_args = Some(array(value)?),
                "model_args" => h.model_args = Some(array(value)?),
                "models" => h.models = Some(array(value)?),
                "models_command" => h.models_command = Some(array(value)?),
                "models_json_key" => h.models_json_key = Some(string(value)?),
                "models_column" => h.models_column = Some(column(value)?),
                "models_skip_lines" => h.models_skip_lines = Some(column(value)?),
                "enabled" => h.enabled = Some(boolean(value)?),
                other => {
                    return Err(format!(
                        "line {}: unknown key `{}` in harness `{}` (known: label, command, args, prompt, brief_args, resume_args, model_args, models, models_command, models_json_key, models_column, models_skip_lines, enabled)",
                        line_no, display_safe(other, false), display_safe(name, false)
                    ))
                }
            }
        }
        Section::Root => {
            return Err(format!(
                "line {}: key `{}` is outside any section; add [general] or [harnesses.NAME]",
                line_no,
                display_safe(&key, false)
            ))
        }
        Section::Ignored => {
            return Err(format!(
            "line {}: unknown section (expected [general], [harnesses.NAME] or [sandboxes.NAME])",
            line_no
        ))
        }
    }
    Ok(())
}

fn bracket_depth(value: &str) -> i32 {
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for ch in value.chars() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' && quote.is_some() {
            escaped = true;
            continue;
        }
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => quote = Some(ch),
            '[' => depth += 1,
            ']' => depth -= 1,
            _ => {}
        }
    }
    depth
}

enum Section {
    Root,
    General,
    Harness(String),
    Sandbox(String),
    Ignored,
}

/// Split one config line in a single pass: strip a trailing `#` comment
/// (respecting quotes and backslash escapes inside them) and locate the first
/// unquoted `=`. Returns the comment-free line, trimmed, plus the key/value
/// slices when the line is an assignment. A blank or comment-only line yields
/// `("", None)`; a section header (`[name]`) yields the header text and `None`,
/// and the caller keeps its own `starts_with('[')` branch.
///
/// The slices borrow `raw`, so the hot path of `parse` allocates nothing; only
/// the multi-line array join still builds a `String`.
fn split_line(raw: &str) -> (&str, Option<(&str, &str)>) {
    let bytes = raw.as_bytes();
    let mut quote: Option<u8> = None;
    let mut escaped = false;
    let mut eq: Option<usize> = None;
    let mut end = bytes.len();
    for (i, &c) in bytes.iter().enumerate() {
        if escaped {
            escaped = false;
            continue;
        }
        if let Some(q) = quote {
            if c == b'\\' {
                escaped = true;
            } else if c == q {
                quote = None;
            }
            continue;
        }
        match c {
            b'"' | b'\'' => quote = Some(c),
            b'#' => {
                end = i;
                break;
            }
            b'=' if eq.is_none() => eq = Some(i),
            _ => {}
        }
    }
    // Trim by byte offsets rather than `trim()`, so the `=` index stays valid.
    let head = &raw[..end];
    let line = head.trim();
    let start = head.len() - head.trim_start().len();
    let assignment = eq.map(|i| {
        let i = i - start;
        (&line[..i], &line[i + 1..])
    });
    (line, assignment)
}

fn parse_string(value: &str) -> Result<String, String> {
    let v = value.trim();
    if v.is_empty() {
        return Ok(String::new());
    }
    unquote(v)
}

pub(crate) fn unquote(v: &str) -> Result<String, String> {
    let v = v.trim();
    if v.starts_with('"') || v.starts_with('\'') {
        let quote = v.chars().next().unwrap();
        if v.len() < 2 || !v.ends_with(quote) {
            return Err(format!("unterminated string (missing closing {})", quote));
        }
        // Reject trailing text after the closing quote: `"echo" extra` is a
        // config mistake, not an executable name containing spaces.
        let inner = &v[1..v.len() - 1];
        if quote == '"' && inner.contains('"') && !inner.contains("\\\"") {
            return Err("unexpected text after closing quote".to_string());
        }
    }
    if v.len() >= 2 && v.starts_with('"') && v.ends_with('"') {
        unescape(&v[1..v.len() - 1])
    } else if v.len() >= 2 && v.starts_with('\'') && v.ends_with('\'') {
        Ok(v[1..v.len() - 1].to_string())
    } else {
        Ok(v.to_string())
    }
}

fn unescape(s: &str) -> Result<String, String> {
    let mut out = String::new();
    let mut chars = s.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('"') => out.push('"'),
            Some('\\') => out.push('\\'),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    Ok(out)
}

fn parse_bool(value: &str) -> Result<bool, String> {
    match value.trim() {
        "true" => Ok(true),
        "false" => Ok(false),
        other => Err(format!(
            "expected true or false, got `{}`",
            display_safe(other, false)
        )),
    }
}

fn parse_network(value: &str) -> Result<NetworkMode, String> {
    match value.trim() {
        "true" => Ok(NetworkMode::Shared),
        "false" => Ok(NetworkMode::Isolated),
        "\"filtered\"" | "'filtered'" | "filtered" => Ok(NetworkMode::Filtered),
        other => Err(format!(
            "expected true, false or \"filtered\", got `{}`",
            display_safe(other, false)
        )),
    }
}

/// A TCP port a profile may bridge in from the host loopback.
///
/// `0` is refused even though it parses: binding port 0 asks the kernel for an
/// ephemeral port, which is never the port the harness dials. The caller names
/// the profile; this only names the bad value.
pub(crate) fn parse_port(value: &str) -> Result<u16, String> {
    let text = value.trim();
    let port: u32 = text
        .parse()
        .map_err(|_| format!("port `{}` is not a number", display_safe(text, false)))?;
    if !(1..=u16::MAX as u32).contains(&port) {
        return Err(format!(
            "port `{}` is out of range (1-65535)",
            display_safe(text, false)
        ));
    }
    Ok(port as u16)
}

/// A host name the filter can resolve. Reject URLs, ports and wildcards here:
/// accepting one would generate a rule for a name that never resolves, so the
/// sandbox would silently reach nothing.
fn validate_domain(domain: &str) -> Result<(), String> {
    let fail = |why: &str| {
        Err(format!(
            "invalid domain `{}` in allow_domains: {}",
            display_safe(domain, false),
            why
        ))
    };
    if domain.is_empty() {
        return fail("empty name");
    }
    if domain.len() > 253 {
        return fail("longer than 253 characters");
    }
    if domain != domain.trim() {
        return fail("leading or trailing whitespace");
    }
    if domain.contains("://")
        || domain.contains('/')
        || domain.contains(':')
        || domain.contains(' ')
    {
        return fail("expected a bare host name, not a URL or address:port");
    }
    if domain.starts_with('.') || domain.ends_with('.') || domain.contains("..") {
        return fail("empty label");
    }
    for label in domain.split('.') {
        if label.is_empty() || label.len() > 63 {
            return fail("each label must be 1..63 characters");
        }
        if label.starts_with('-') || label.ends_with('-') {
            return fail("a label cannot start or end with '-'");
        }
        if !label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            return fail("only ASCII letters, digits, '-' and '.' are allowed");
        }
    }
    Ok(())
}

fn parse_array(value: &str) -> Result<Vec<String>, String> {
    let v = value.trim();
    if !v.starts_with('[') || !v.ends_with(']') {
        return Err(format!(
            "expected a string array, got `{}`",
            display_safe(v, false)
        ));
    }
    let inner = &v[1..v.len() - 1];
    let mut items = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for ch in inner.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
            continue;
        }
        if ch == '\\' && quote.is_some() {
            current.push(ch);
            escaped = true;
            continue;
        }
        if let Some(q) = quote {
            current.push(ch);
            if ch == q {
                quote = None;
            }
            continue;
        }
        if ch == '"' || ch == '\'' {
            quote = Some(ch);
            current.push(ch);
            continue;
        }
        if ch == ',' {
            let item = current.trim();
            if !item.is_empty() {
                items.push(parse_string(item)?);
            }
            current.clear();
            continue;
        }
        current.push(ch);
    }
    if quote.is_some() {
        return Err("unterminated string in array".to_string());
    }
    let item = current.trim();
    if !item.is_empty() {
        items.push(parse_string(item)?);
    }
    Ok(items)
}

pub fn default_config_text() -> String {
    let cfg = Config::default();
    let mut out = String::new();
    out.push_str("# Multiplexeur — mx workers, each in its own harness session\n");
    out.push_str("# This file is safe to commit with your project.\n\n");
    out.push_str("[general]\n");
    out.push_str(&format!(
        "default_harness = \"{}\"\n",
        cfg.general.default_harness
    ));
    out.push_str(&format!(
        "session_prefix = \"{}\"\n",
        cfg.general.session_prefix
    ));
    out.push_str(&format!(
        "return_key = \"{}\"   # prefix key in worker sessions\n",
        cfg.general.return_key
    ));
    out.push_str("status_hint = true      # show a return hint in worker status bars\n");
    out.push_str("brief = true            # introduce mx workers alongside built-in subagents\n");
    out.push_str("# brief_extra = \"Project-specific rules for every worker.\"\n");
    out.push_str("# restore_on_start = true   # recreate workers after a reboot\n");
    out.push_str("# orchestrator_session = \"main\"\n");
    out.push_str("# socket = \"default\"\n");
    out.push_str("# default_sandbox = \"strict\"   # apply a [sandboxes.*] profile by default\n");
    out.push_str(&format!(
        "turn_retry_max = {}          # re-check a failing turn this many times, then set status=error\n",
        cfg.general.turn_retry_max
    ));
    out.push_str(&format!(
        "turn_retry_backoff_ms = {}   # base backoff between re-checks (1s, 2s, 4s, capped at 30s)\n\n",
        cfg.general.turn_retry_backoff_ms
    ));
    out.push_str("# idle_timeout_secs = 1800   # surface a stuck `running` worker as `waiting` (0 = off)\n\n");
    for h in &cfg.harnesses {
        out.push_str(&format!("[harnesses.{}]\n", h.name));
        out.push_str(&format!("label = \"{}\"\n", h.label));
        out.push_str(&format!("command = \"{}\"\n", h.command));
        // The harness's own args matter: Codex blocks on an approval prompt
        // and loses its scrollback unless it is launched unattended with
        // --no-alt-screen. Writing a blanket `args = []` silently dropped
        // them for every project created by `mx init`.
        out.push_str(&format!("args = {}\n", toml_string_array(&h.args)));
        // Same for the prompt: free-pi and freebuff reject a positional task
        // and must keep `prompt = ""`, or every worker spawned from a generated
        // config dies on an unknown argument.
        if h.prompt == "{task}" {
            out.push_str("prompt = \"{task}\"   # empty string = open interactively\n");
        } else {
            out.push_str(&format!(
                "prompt = {}   # empty string = open interactively\n",
                toml_string(&h.prompt)
            ));
        }
        if h.brief_args.is_empty() {
            out.push_str("brief_args = []\n");
        } else {
            out.push_str(&format!(
                "brief_args = {}\n",
                toml_string_array(&h.brief_args)
            ));
        }
        if !h.resume_args.is_empty() {
            let args = h
                .resume_args
                .iter()
                .map(|a| toml_string(a))
                .collect::<Vec<_>>()
                .join(", ");
            out.push_str(&format!("resume_args = [{}]\n", args));
        }
        out.push('\n');
    }
    out.push_str("# A worker can run inside bubblewrap:\n");
    out.push_str(
        "#   mx worker spawn --name audit --sandbox strict --mx-tools parent-only --task \"...\"\n",
    );
    out.push_str("# [sandboxes.research]\n");
    out.push_str("# command = \"bwrap\"\n");
    out.push_str("# read_only = [\"/\"]\n");
    out.push_str("# network = \"filtered\"   # true, false, or filtered + allow_domains\n");
    out.push_str("# allow_domains = [\"pypi.org\", \"files.pythonhosted.org\"]\n\n");
    out.push_str("# [sandboxes.strict]\n");
    out.push_str("# command = \"bwrap\"\n");
    out.push_str("# read_only = [\"/\"]\n");
    out.push_str(
        "# writable = [\"{dir}\"]   # harness state dirs go here too, e.g. \"{home}/.codex\"\n",
    );
    out.push_str("# network = true          # false needs working --unshare-net\n");
    out.push_str("# memory_mb = 2048        # cap RAM via cgroup v2 memory.max (best effort)\n");
    out.push_str("# extra_args = []\n");
    out
}

/// Render a string list as a TOML array. Backslashes and quotes must survive
/// a re-parse, or `mx init` could write a config it then refuses to load.
fn toml_string_array(values: &[String]) -> String {
    let items: Vec<String> = values.iter().map(|a| toml_string(a)).collect();
    format!("[{}]", items.join(", "))
}

/// Quote and escape one TOML string. Backslashes are escaped first, or the
/// backslash a `\"` just produced would be doubled.
fn toml_string(value: &str) -> String {
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}

pub fn orchestrator_instructions() -> String {
    format!(
        r#"# Multiplexeur orchestrator notes

You are the orchestrator. Instead of running subagents inline, give each one
its own tmux session and coding harness, then keep the main session for
coordination.

Before your first `mx worker spawn`, run `mx orchestrator-skill` and follow the
supervision playbook; `mx orchestrator-skill --checklist` prints the full
reference. It ships inside mx, so the same text works in every harness. OpenCode
also advertises it as the `orchestrator-supervision` skill.

Create a worker:

    mx worker spawn --name reviewer --harness claude --task "Review the auth changes"

Restrict a worker and isolate it:

    mx worker spawn --name audit --sandbox strict --mx-tools parent-only \
        --task "Read the config and report back"

`--mx-tools parent-only` lets the worker call only `message_parent`; the mx
MCP server refuses every other tool. `--sandbox PROFILE` applies a
[sandboxes.PROFILE] bubblewrap profile.

Useful commands:

    mx worker list --json         machine-readable worker list
    mx worker status reviewer running   running|waiting|done|error|paused|killed
    mx worker send reviewer "message"   type a message into the worker
    mx worker wait [NAME...]      wait for workers to finish
    mx back                      return to the orchestrator session
    mx worker restart reviewer [--fresh]  restart, resuming OMP by default
    mx worker kill reviewer       close the session

The interface documents itself: `mx worker spawn --help` lists the exact
spawn options, and `mx sandbox --help` explains the isolation profiles. Both
name the capabilities that are not implemented yet, so prefer them over
reconstructing behaviour from the mx source tree.

Keep one task per worker, name workers by role, and ask them to report completion
with `mx worker status done` from inside their session. Inspect them with `mx worker open`.

Native tools: {}.

Configuration: .mx/config.toml
"#,
        crate::mcpconfig::TOOL_NAMES
            .iter()
            .copied()
            .chain(std::iter::once(crate::mcpconfig::FEEDBACK_TOOL))
            .collect::<Vec<_>>()
            .join(", ")
    )
}

/// The objective lines of a brief, as one element of the brief array. Empty
/// string when the worker belongs to no objective, so the brief keeps its
/// shape without a dangling heading.
fn objective_block(vars: &Vars) -> String {
    if vars.objective.is_empty() {
        return String::new();
    }
    let mut out = format!(
        "- You share the objective `{}` with every other worker spawned for it.",
        vars.objective
    );
    if vars.objective_text.is_empty() {
        out.push_str(&format!(
            "\n  Its document is {}/.mx/objectives/{}.md (not written yet).",
            vars.root, vars.objective
        ));
        return out;
    }
    out.push_str(&format!(
        "\n  Objective `{}` ({}/.mx/objectives/{}.md):",
        vars.objective, vars.root, vars.objective
    ));
    for line in vars.objective_text.lines() {
        out.push_str("\n  | ");
        out.push_str(line);
    }
    out
}

/// The brief passed to every harness started by mx. Most harnesses receive it
/// through `brief_args`; OMP receives it through `MX_BRIEF`. It introduces mx
/// workers as an additional capability; built-in subagents remain available.
/// The capability section comes from [`crate::mcpconfig::capability_lines_for`],
/// so the system prompt, the project context file and the Codex note cannot
/// drift apart again, and `policy` is the worker's own: a restricted worker
/// reads an inventory it can actually call.
pub fn brief(vars: &Vars, policy: &crate::policy::ToolPolicy) -> String {
    let parent = if vars.parent.is_empty() {
        "none (root)"
    } else {
        vars.parent
    };
    let orchestrator = if vars.orchestrator.is_empty() {
        "unknown"
    } else {
        vars.orchestrator
    };
    // Build the brief into one pre-sized buffer, pushing a separating newline
    // only between lines, instead of allocating ~50 `String`s and joining them.
    let mut out = String::with_capacity(2048);
    let mut first = true;
    macro_rules! line {
        ($text:expr) => {{
            if !first {
                out.push('\n');
            }
            out.push_str(&$text);
            first = false;
        }};
    }
    line!(format!("You are mx worker {} working in {}.", vars.name, vars.dir));
    line!(String::new());
    // The capability section is one canonical text, narrowed to this worker's
    // policy: a restricted worker must not read an inventory of tools its next
    // call is refused.
    for l in crate::mcpconfig::capability_lines_for(policy) {
        line!(l);
    }
    // The report channel is the way a worker finishes, so it is only useful to a
    // policy that can actually reach the parent; `submit-result` is gated as
    // `message_parent`, and the reader's half names `read_worker`.
    if policy.allows("message_parent") {
        line!("- Finish by reporting a result your parent can read back:".to_string());
        line!("    mx worker submit-result --summary \"what you did\" [--files a,b] [--fail]"
            .to_string());
        line!("  It appends one structured line to your outbox and sets your status, so".to_string());
        line!("  your parent stops waiting for you and gets your answer. `mx worker status"
            .to_string());
        line!("  done` sets the status alone; use it when there is no result to report.".to_string());
        if policy.allows("read_worker") {
            line!("  Your parent reads the line with `mx worker inbox NAME`, or the".to_string());
            line!(
                "  `read_worker` tool with inbox:true - one read, then it is consumed.".to_string()
            );
        }
    }
    line!(objective_block(vars));
    line!("- When your own task is finished, set your status to done and stop.".to_string());
    line!(String::new());
    line!(format!("Project root: {}. mx state: {}/.mx", vars.root, vars.root));
    line!(format!("Working directory: {}.", vars.dir));
    line!(format!(
        "Parent: {}. Orchestrator session: {}.",
        parent, orchestrator
    ));
    // Silence the unused-assignment warning on the macro's final `first = false`.
    let _ = first;
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_sections_and_merges_defaults() {
        let layer = parse(
            r#"
            [general]
            default_harness = "codex"
            status_hint = false
            # a comment

            [harnesses.claude]
            command = "/opt/claude"
            args = ["--model", "opus"]
            prompt = ""

            [harnesses.zed]
            command = "zed-agent"
            label = "Zed"
            "#,
        )
        .unwrap();
        let mut cfg = Config::default();
        cfg.apply(layer);
        cfg.normalize().unwrap();
        assert_eq!(cfg.general.default_harness, "codex");
        assert!(!cfg.general.status_hint);
        let claude = cfg.harness("claude").unwrap();
        assert_eq!(claude.command, "/opt/claude");
        assert_eq!(claude.args, vec!["--model", "opus"]);
        assert_eq!(claude.prompt, "");
        assert_eq!(cfg.harness("zed").unwrap().label, "Zed");
    }

    #[test]
    fn a_disabled_harness_disappears_from_every_lookup() {
        let layer = parse(
            r#"
            [general]
            default_harness = "mine"

            [harnesses.claude]
            enabled = false

            [harnesses.mine]
            command = "mine-agent"
            models_json_key = "selector"
            "#,
        )
        .unwrap();
        let mut cfg = Config::default();
        cfg.apply(layer);
        cfg.normalize().unwrap();
        assert!(cfg
            .harnesses
            .iter()
            .any(|h| h.name == "claude" && !h.enabled));
        assert!(cfg.harness("claude").is_none());
        assert!(!cfg.pickable_harnesses().iter().any(|h| h.name == "claude"));
        assert_eq!(cfg.harness("mine").unwrap().models_json_key, "selector");
        assert_eq!(cfg.general.default_harness, "mine");
    }

    #[test]
    fn a_disabled_default_harness_is_refused() {
        let layer = parse(
            r#"
            [general]
            default_harness = "claude"

            [harnesses.claude]
            enabled = false

            [harnesses.mine]
            command = "mine-agent"
            "#,
        )
        .unwrap();
        let mut cfg = Config::default();
        cfg.apply(layer);
        let err = cfg.normalize().unwrap_err();
        assert!(err.contains("default_harness"), "{err}");
        // The available list is the enabled set only: `claude` is named once,
        // as the rejected default, never as a choice.
        assert!(err.ends_with("mine)"), "{err}");
    }

    #[test]
    fn commands_quote_user_text() {
        let cfg = Config::default();
        let h = cfg.harness("claude").unwrap();
        let vars = Vars {
            name: "r",
            task: "fix it's $HOME `now`",
            dir: "/tmp",
            session: "mx-r",
            orchestrator: "main",
            parent: "",
            root: "/tmp",
            brief: "",
            mcp_args: &[],
            prime_session_file: "",
            prime_session_id: "",
            home: "",
            uid: "",
            runtime: "",
            objective: "",
            objective_text: "",
            model: "",
        };
        let cmd = h.build_command(&vars);
        assert_eq!(cmd, "claude 'fix it'\\''s $HOME `now`'");
    }

    #[test]
    fn empty_task_opens_interactively() {
        let cfg = Config::default();
        let h = cfg.harness("pi").unwrap();
        let vars = Vars {
            name: "r",
            task: "",
            dir: "/tmp",
            session: "mx-r",
            orchestrator: "main",
            parent: "",
            root: "/tmp",
            brief: "",
            mcp_args: &[],
            prime_session_file: "",
            prime_session_id: "",
            home: "",
            uid: "",
            runtime: "",
            objective: "",
            objective_text: "",
            model: "",
        };
        assert_eq!(h.build_command(&vars), "pi");
    }

    #[test]
    fn placeholders_are_expanded_once() {
        let vars = Vars {
            name: "r",
            task: "document {dir} and {name}",
            dir: "/secret/path",
            session: "mx-r",
            orchestrator: "main",
            parent: "",
            root: "/tmp",
            brief: "",
            mcp_args: &[],
            prime_session_file: "",
            prime_session_id: "",
            home: "",
            uid: "",
            runtime: "",
            objective: "",
            objective_text: "",
            model: "",
        };
        assert_eq!(expand("{task}", &vars), "document {dir} and {name}");
        assert_eq!(
            expand("{dir}/{task}", &vars),
            "/secret/path/document {dir} and {name}"
        );
    }

    #[test]
    fn model_is_only_a_model_args_placeholder() {
        let vars = Vars {
            name: "r",
            task: "say {model}",
            dir: "/tmp",
            session: "s",
            orchestrator: "m",
            parent: "",
            root: "/tmp",
            brief: "",
            mcp_args: &[],
            prime_session_file: "",
            prime_session_id: "",
            home: "",
            uid: "",
            runtime: "",
            objective: "",
            objective_text: "",
            model: "sonnet",
        };
        assert_eq!(expand("{task}", &vars), "say {model}");
        assert_eq!(expand("{model}", &vars), "{model}");
        assert_eq!(expand_model("--model={model}", &vars), "--model=sonnet");
    }

    #[test]
    fn unknown_placeholder_is_literal() {
        let vars = Vars {
            name: "r",
            task: "",
            dir: "/tmp",
            session: "s",
            orchestrator: "m",
            parent: "",
            root: "/tmp",
            brief: "",
            mcp_args: &[],
            prime_session_file: "",
            prime_session_id: "",
            home: "",
            uid: "",
            runtime: "",
            objective: "",
            objective_text: "",
            model: "",
        };
        assert_eq!(expand("a {unknown} b {name}", &vars), "a {unknown} b r");
        assert_eq!(expand("unterminated {name", &vars), "unterminated {name");
    }

    #[test]
    fn command_with_spaces_is_quoted() {
        let h = Harness {
            name: "custom".into(),
            label: "Custom".into(),
            command: "/opt/My Tools/agent".into(),
            args: vec![],
            prompt: String::new(),
            brief_args: vec![],
            resume_args: vec![],
            model_args: vec![],
            models: vec![],
            models_command: vec![],
            models_json_key: String::new(),
            models_column: 0,
            models_skip_lines: 0,
            enabled: true,
        };
        let vars = Vars {
            name: "r",
            task: "",
            dir: "/tmp",
            session: "s",
            orchestrator: "m",
            parent: "",
            root: "/tmp",
            brief: "",
            mcp_args: &[],
            prime_session_file: "",
            prime_session_id: "",
            home: "",
            uid: "",
            runtime: "",
            objective: "",
            objective_text: "",
            model: "",
        };
        assert_eq!(h.build_command(&vars), "'/opt/My Tools/agent'");
    }

    #[test]
    fn omp_brief_args_migrate_the_legacy_vector_only() {
        let mut cfg = Config::default();
        let omp = cfg.harnesses.iter_mut().find(|h| h.name == "omp").unwrap();
        omp.brief_args = vec!["--append-system-prompt".into(), "{brief}".into()];
        cfg.normalize().unwrap();
        assert!(cfg.harness("omp").unwrap().brief_args.is_empty());

        let mut cfg = Config::default();
        let omp = cfg.harnesses.iter_mut().find(|h| h.name == "omp").unwrap();
        omp.brief_args = vec!["--custom".into(), "{brief}".into()];
        cfg.normalize().unwrap();
        assert_eq!(
            cfg.harness("omp").unwrap().brief_args,
            vec!["--custom", "{brief}"]
        );
    }

    #[test]
    fn generated_config_does_not_append_the_brief_to_omp() {
        let text = default_config_text();
        let omp = text.split("[harnesses.omp]").nth(1).unwrap();
        let omp = omp.split("[harnesses.").next().unwrap();
        assert!(omp.contains("brief_args = []"), "{omp}");
        assert!(!omp.contains("--append-system-prompt"), "{omp}");
    }

    #[test]
    fn sandbox_profiles_merge_and_validate() {
        let layer = parse(
            r#"
            [general]
            default_sandbox = "strict"

            [sandboxes.strict]
            read_only = ["/"]
            writable = ["{dir}", "{home}/.codex"]
            network = false

            [sandboxes.loose]
            command = "/usr/bin/bwrap"
            "#,
        )
        .unwrap();
        let mut cfg = Config::default();
        cfg.apply(layer);
        cfg.normalize().unwrap();
        assert_eq!(cfg.general.default_sandbox, "strict");
        let strict = cfg.sandbox("strict").unwrap();
        assert_eq!(strict.command, "bwrap");
        assert_eq!(strict.network, NetworkMode::Isolated);
        assert_eq!(strict.writable.len(), 2);
        let loose = cfg.sandbox("loose").unwrap();
        assert_eq!(loose.read_only, vec!["/"]);
        assert_eq!(loose.network, NetworkMode::Shared);
    }

    #[test]
    fn filtered_network_parses_with_allow_domains() {
        let layer = parse(
            r#"
            [sandboxes.research]
            read_only = ["/"]
            network = "filtered"
            allow_domains = ["pypi.org", "api.binance.com", "export.arxiv.org"]
            "#,
        )
        .unwrap();
        let mut cfg = Config::default();
        cfg.apply(layer);
        cfg.normalize().unwrap();
        let research = cfg.sandbox("research").unwrap();
        assert_eq!(research.network, NetworkMode::Filtered);
        assert_eq!(
            research.allow_domains,
            vec!["pypi.org", "api.binance.com", "export.arxiv.org"]
        );
    }

    #[test]
    fn invalid_allow_domain_fails_with_its_line() {
        let err = parse(
            "[sandboxes.research]\nnetwork = \"filtered\"\nallow_domains = [\n  \"https://pypi.org/simple\",\n]\n",
        )
        .unwrap_err();
        assert!(err.contains("line 3"), "{err}");
        assert!(err.contains("invalid domain"), "{err}");
    }

    #[test]
    fn allow_domains_require_a_filtered_network() {
        let layer = parse("[sandboxes.research]\nnetwork = true\nallow_domains = [\"pypi.org\"]\n")
            .unwrap();
        let mut cfg = Config::default();
        cfg.apply(layer);
        let err = cfg.normalize().unwrap_err();
        assert!(err.contains("network is not \"filtered\""), "{err}");
    }

    #[test]
    fn loopback_ports_parse_and_are_validated() {
        let layer =
            parse("[sandboxes.netoff]\nnetwork = false\nloopback = [8080, 3000]\n").unwrap();
        let mut cfg = Config::default();
        cfg.apply(layer);
        cfg.normalize().unwrap();
        assert_eq!(cfg.sandbox("netoff").unwrap().loopback, vec![8080, 3000]);

        // 0 is not a port (it asks the kernel for an ephemeral one), and a
        // port above 65535 does not fit the type. Both errors name the profile
        // and the value, so the offending line is obvious.
        for bad in ["0", "65536", "99999"] {
            let err = parse(&format!(
                "[sandboxes.netoff]\nnetwork = false\nloopback = [{bad}]\n"
            ))
            .unwrap_err();
            assert!(err.contains("netoff"), "{err}");
            assert!(err.contains(bad), "{err}");
        }
        // A port list is not a path list: a placeholder is never expanded
        // into a number, it is refused as one.
        let err =
            parse("[sandboxes.netoff]\nnetwork = false\nloopback = [\"{dir}\"]\n").unwrap_err();
        assert!(err.contains("not a number"), "{err}");
        assert_eq!(65535, parse_port("65535").unwrap());
        assert!(parse_port("-1").is_err());
    }

    #[test]
    fn memory_mb_parses_and_is_validated() {
        let layer = parse("[sandboxes.capped]\nmemory_mb = 2048\n").unwrap();
        let mut cfg = Config::default();
        cfg.apply(layer);
        cfg.normalize().unwrap();
        assert_eq!(cfg.sandbox("capped").unwrap().memory_mb, Some(2048));

        // Absent means unlimited: a profile that does not set it stays `None`.
        let layer = parse("[sandboxes.strict]\nread_only = [\"/\"]\n").unwrap();
        let mut cfg = Config::default();
        cfg.apply(layer);
        cfg.normalize().unwrap();
        assert_eq!(cfg.sandbox("strict").unwrap().memory_mb, None);

        // 0 would deny all memory, and a non-number is not a mebibyte count:
        // both fail at parse time with the offending line.
        for bad in ["0", "not-a-number", "-1"] {
            let err = parse(&format!("[sandboxes.capped]\nmemory_mb = {bad}\n")).unwrap_err();
            assert!(err.contains("memory_mb"), "{bad}: {err}");
        }
    }

    #[test]
    fn a_profile_without_loopback_has_no_bridge() {
        let layer = parse("[sandboxes.strict]\nread_only = [\"/\"]\n").unwrap();
        let mut cfg = Config::default();
        cfg.apply(layer);
        cfg.normalize().unwrap();
        assert!(cfg.sandbox("strict").unwrap().loopback.is_empty());
    }

    #[test]
    fn unknown_default_sandbox_is_rejected() {
        let layer = parse("[general]\ndefault_sandbox = \"nope\"\n").unwrap();
        let mut cfg = Config::default();
        cfg.apply(layer);
        let err = cfg.normalize().unwrap_err();
        assert!(err.contains("not configured"), "{err}");
    }

    #[test]
    fn sandbox_without_a_read_only_path_is_rejected() {
        let layer = parse("[sandboxes.x]\nread_only = []\n").unwrap();
        let mut cfg = Config::default();
        cfg.apply(layer);
        let err = cfg.normalize().unwrap_err();
        assert!(err.contains("read-only"), "{err}");
    }

    #[test]
    fn health_placeholder_expands_only_in_sandbox_paths() {
        let cfg = Config::default();
        let h = cfg.harness("claude").unwrap();
        let vars = Vars {
            name: "r",
            task: "x",
            dir: "/tmp",
            session: "s",
            orchestrator: "m",
            parent: "",
            root: "/tmp",
            brief: "",
            mcp_args: &[],
            prime_session_file: "",
            prime_session_id: "",
            home: "/home/u",
            uid: "",
            runtime: "",
            objective: "",
            objective_text: "",
            model: "",
        };
        assert_eq!(expand("{home}/.codex", &vars), "/home/u/.codex");
        // A task that mentions {home} must stay literal.
        assert_eq!(h.build_command(&vars), "claude x");
    }

    #[test]
    fn brief_and_instructions_name_every_tool() {
        let vars = Vars {
            name: "r",
            task: "x",
            dir: "/tmp",
            session: "mx-r",
            orchestrator: "main",
            parent: "",
            root: "/tmp",
            brief: "",
            mcp_args: &[],
            prime_session_file: "",
            prime_session_id: "",
            home: "",
            uid: "",
            runtime: "",
            objective: "",
            objective_text: "",
            model: "",
        };
        let brief_text = brief(&vars, &crate::policy::ToolPolicy::all());
        let instructions = orchestrator_instructions();
        for name in crate::mcpconfig::TOOL_NAMES
            .iter()
            .copied()
            .chain(std::iter::once(crate::mcpconfig::FEEDBACK_TOOL))
        {
            assert!(brief_text.contains(name), "{} missing from brief", name);
            assert!(
                instructions.contains(name),
                "{} missing from orchestrator instructions",
                name
            );
        }
        assert!(!brief_text.contains("mx status done"));
        assert!(!instructions.contains("mx status done"));
    }

    #[test]
    fn orchestrator_instructions_point_at_the_supervision_skill() {
        let notes = orchestrator_instructions();
        assert!(
            notes.contains("orchestrator-supervision"),
            "the orchestrator must be told about the supervision skill"
        );
        let pointer = notes
            .find("Before your first `mx worker spawn`")
            .expect("the pointer must land before the first spawn");
        let example = notes
            .find("Create a worker:")
            .expect("the spawn example must still be there");
        assert!(
            pointer < example,
            "the skill pointer must precede the first spawn example"
        );
        assert!(
            notes.contains("mx orchestrator-skill"),
            "every harness needs the universal command, not an OpenCode skill ID"
        );
        assert!(
            notes.contains("mx orchestrator-skill --checklist"),
            "the deeper reference must be reachable without the skill file"
        );
    }

    #[test]
    fn supervision_skill_is_discoverable_and_names_real_tools() {
        const SKILL: &str = include_str!("../.opencode/skills/orchestrator-supervision/SKILL.md");
        assert!(SKILL.starts_with("---\n"), "skill needs YAML frontmatter");
        assert!(
            SKILL.contains("description:"),
            "skills without a description are not advertised"
        );
        for tool in [
            "spawn_worker",
            "wait_workers",
            "read_worker",
            "message_worker",
        ] {
            assert!(SKILL.contains(tool), "skill omits the {} tool", tool);
        }
        assert!(
            SKILL.contains("references/supervision-checklist.md"),
            "the deep checklist must be reachable from the skill"
        );
    }

    #[test]
    fn codex_defaults_run_unattended_and_keep_scrollback() {
        let cfg = Config::default();
        let codex = cfg.harness("codex").unwrap();
        assert_eq!(
            codex.args,
            vec!["-a", "never", "-s", "workspace-write", "--no-alt-screen"]
        );
    }

    #[test]
    fn generated_config_writes_the_harness_args() {
        let text = default_config_text();
        let codex = text.split("[harnesses.codex]").nth(1).unwrap();
        let codex = codex.split("[harnesses.").next().unwrap();
        assert!(
            codex.contains(r#"args = ["-a", "never", "-s", "workspace-write", "--no-alt-screen"]"#),
            "{codex}"
        );
        // The other harnesses keep an explicit empty list rather than losing
        // the key: a missing key inherits the default, which is not the same.
        let claude = text.split("[harnesses.claude]").nth(1).unwrap();
        let claude = claude.split("[harnesses.").next().unwrap();
        assert!(claude.contains("args = []"), "{claude}");
    }

    #[test]
    fn generated_config_round_trips_through_the_parser() {
        let layer = parse(&default_config_text()).unwrap();
        let mut cfg = Config::default();
        cfg.apply(layer);
        cfg.normalize().unwrap();
        assert_eq!(
            cfg.harness("codex").unwrap().args,
            vec!["-a", "never", "-s", "workspace-write", "--no-alt-screen"]
        );
        // The generated file must keep the two free harnesses launchable: their
        // prompt stays empty (their CLI rejects a positional task), and their
        // resume flag survives the round trip.
        for name in ["freepi", "freebuff"] {
            let harness = cfg.harness(name).unwrap();
            assert_eq!(harness.prompt, "", "{name}");
            assert_eq!(harness.resume_args, vec!["--continue"], "{name}");
        }
        assert_eq!(
            cfg.harness("freepi").unwrap().args,
            vec!["-y", "free-pi-cli@latest"]
        );
        assert_eq!(
            cfg.harness("freebuff").unwrap().args,
            vec!["--trust-agents"]
        );
        // fx keeps the task in argv, so the generated file must not blank it.
        assert_eq!(cfg.harness("fx").unwrap().prompt, "{task}");
        assert_eq!(
            cfg.harness("fx").unwrap().model_args,
            vec!["--model", "{model}"]
        );
        assert_eq!(
            cfg.harness("fx").unwrap().models_command,
            vec!["fx", "models", "--json"]
        );
        assert_eq!(cfg.harness("fx").unwrap().models_json_key, "ids");
        // unharnessed prints a table: the model is the second column, after
        // the header row.
        let unharnessed = cfg.harness("unharnessed").unwrap();
        assert_eq!(unharnessed.models_column, 2);
        assert_eq!(unharnessed.models_skip_lines, 1);
        assert_eq!(
            unharnessed.models_command,
            vec!["unharnessed", "model", "list"]
        );
        assert!(unharnessed.models.is_empty());
        // jcode has no positional prompt and no usable resume flag.
        assert_eq!(cfg.harness("jcode").unwrap().prompt, "");
        assert!(cfg.harness("jcode").unwrap().resume_args.is_empty());
        assert_eq!(
            cfg.harness("jcode").unwrap().models_command,
            vec!["jcode", "model", "list"]
        );
        // OpenCode takes its task through `--prompt` and pins a stable
        // `--session` (the first free argument is the directory to start in, so
        // there is no positional prompt and no resume flag). It has no --model
        // flag: the bare TUI rejects it (only `opencode run` has it), so a model
        // pin is refused instead of killing the pane.
        let opencode = cfg.harness("opencode").unwrap();
        assert_eq!(opencode.prompt, "");
        assert_eq!(
            opencode.args,
            vec!["--prompt", "{task}", "--session", "ses_{session}"]
        );
        assert!(opencode.resume_args.is_empty());
        assert!(opencode.brief_args.is_empty());
        assert!(opencode.model_args.is_empty());
        assert_eq!(opencode.models_command, vec!["opencode", "models"]);
        // pi 1.7.0 takes --model <pattern> and prints a table catalog.
        let pi = cfg.harness("pi").unwrap();
        assert_eq!(pi.model_args, vec!["--model", "{model}"]);
        assert_eq!(pi.models_command, vec!["pi", "--list-models"]);
        assert_eq!((pi.models_column, pi.models_skip_lines), (2, 1));
        // Unharnessed keeps the task in argv, takes --model and
        // --append-system-prompt, and resumes through its per-worker session
        // directory (so resume_args is empty here).
        let uh = cfg.harness("unharnessed").unwrap();
        assert_eq!(uh.prompt, "{task}");
        assert_eq!(uh.resume_args, vec!["--continue"]);
        assert_eq!(uh.brief_args, vec!["--append-system-prompt", "{brief}"]);
        assert_eq!(uh.model_args, vec!["--model", "{model}"]);
        // `unharnessed model list` prints a table, so the catalog is read by
        // column after its header row; the generated file must keep both.
        assert_eq!(uh.models_command, vec!["unharnessed", "model", "list"]);
        assert_eq!((uh.models_column, uh.models_skip_lines), (2, 1));
    }

    #[test]
    fn toml_arrays_escape_quotes_and_backslashes() {
        let values = ["a\\b".to_string(), "say \"hi\"".to_string()];
        let text = format!("[harnesses.x]\nargs = {}\n", toml_string_array(&values));
        let layer = parse(&text).unwrap();
        assert_eq!(layer.harnesses[0].args.as_deref(), Some(&values[..]));
    }

    #[test]
    fn hash_inside_a_quoted_value_is_not_a_comment() {
        // split_line must not start a comment inside a quoted value.
        let layer = parse(
            r#"
            [harnesses.claude]
            prompt = "review PR #42"
            "#,
        )
        .unwrap();
        assert_eq!(layer.harnesses[0].prompt.as_deref(), Some("review PR #42"));

        // A real comment after the closing quote is still stripped.
        let layer = parse(
            r#"
            [harnesses.claude]
            prompt = "review PR #42" # trailing comment
            "#,
        )
        .unwrap();
        assert_eq!(layer.harnesses[0].prompt.as_deref(), Some("review PR #42"));
    }

    #[test]
    fn equals_inside_a_quoted_value_is_not_the_assignment() {
        // split_line must ignore `=` inside a quoted value and split on the
        // first (assignment) `=` only.
        let layer = parse(
            r#"
            [harnesses.claude]
            prompt = "a=b=c"
            "#,
        )
        .unwrap();
        assert_eq!(layer.harnesses[0].prompt.as_deref(), Some("a=b=c"));
    }

    #[test]
    fn multi_line_array_spans_lines_until_brackets_balance() {
        // bracket_depth > 0 keeps the value pending across lines until the
        // brackets balance, then the joined value is parsed as one array.
        let layer = parse(
            r#"
            [harnesses.claude]
            args = [
              "--model",
              "opus",
            ]
            prompt = "hi"
            "#,
        )
        .unwrap();
        assert_eq!(
            layer.harnesses[0].args.as_deref(),
            Some(&["--model".to_string(), "opus".to_string()][..])
        );
        // The line after the closing bracket is parsed normally.
        assert_eq!(layer.harnesses[0].prompt.as_deref(), Some("hi"));
    }

    #[test]
    fn an_unterminated_multi_line_array_is_rejected() {
        let err = parse("[harnesses.claude]\nargs = [\n  \"--model\",\n").unwrap_err();
        assert!(err.contains("unterminated array"), "{err}");
    }

    #[test]
    fn unescape_handles_the_documented_escapes() {
        // \n \t \r \\ \" are the recognised escapes inside a double-quoted
        // value; each becomes the byte it names.
        let layer = parse(
            r#"
            [harnesses.claude]
            prompt = "a\nb\tc\rd\\e\"f"
            "#,
        )
        .unwrap();
        assert_eq!(
            layer.harnesses[0].prompt.as_deref(),
            Some("a\nb\tc\rd\\e\"f")
        );

        // A single-quoted value is literal: no escape processing.
        let layer = parse(
            r#"
            [harnesses.claude]
            prompt = 'a\nb'
            "#,
        )
        .unwrap();
        assert_eq!(layer.harnesses[0].prompt.as_deref(), Some(r"a\nb"));
    }
}
