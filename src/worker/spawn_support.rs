use super::{depth_in, infer_parent, orchestrator_session_among, Health, SpawnRequest};
use crate::config::{Config, Vars};
use crate::registry::Worker;
use crate::tmux::Tmux;
use crate::util::display_safe;
use std::path::{Path, PathBuf};

/// The machine-wide placeholder values a spawn puts in `Vars`
/// (`{home}`/`{uid}`/`{runtime}`), computed once here so a spawn and every
/// surface that predicts one (`doctor`, `mx config`, the
/// missing-binary hint below) expand a harness command with the same values
/// instead of copies that drift apart.
pub(crate) struct MachineVars {
    pub home: String,
    pub uid: String,
    pub runtime: String,
}

impl MachineVars {
    pub(crate) fn new() -> Self {
        Self {
            home: crate::util::home_dir().map_or_default(|h| h.display().to_string()),
            uid: crate::util::uid().to_string(),
            runtime: crate::util::runtime_dir(),
        }
    }
}

/// The one constructor of a launch's placeholder vocabulary.
///
/// A spawn used to fill `Vars` twice — once for the brief, once for the command
/// line — with different machine values (`""` versus the real ones), so a
/// `{home}` added to a brief line would have stayed literal while the command
/// it describes carried the path. Both sides now go through here over the same
/// [`MachineVars`], which is what keeps a placeholder one value instead of two.
#[expect(
    clippy::too_many_arguments,
    reason = "the placeholder vocabulary is the tmux/env contract; a struct would only move the names one screen away"
)]
pub(crate) fn launch_vars<'a>(
    name: &'a str,
    task: &'a str,
    dir: &'a str,
    session: &'a str,
    orchestrator: &'a str,
    parent: &'a str,
    root: &'a str,
    brief: &'a str,
    model: &'a str,
    plan_args: &'a [String],
    machine: &'a MachineVars,
    objective: &'a str,
    objective_text: &'a str,
) -> Vars<'a> {
    Vars {
        name,
        task,
        dir,
        session,
        orchestrator,
        parent,
        root,
        brief,
        model,
        plan_args,
        home: &machine.home,
        uid: &machine.uid,
        runtime: &machine.runtime,
        objective,
        objective_text,
    }
}

/// The executable a configured harness launches: the whole `command`,
/// placeholder-expanded exactly as a spawn expands it (`{home}`/`{uid}`/
/// `{runtime}`/`{root}` real, the worker-scoped placeholders empty outside a
/// spawn) and taken as ONE executable, never split at the first space. That
/// is the `Harness::build_command` contract (`config/build.rs` quotes the
/// expanded command as a single shell word), so a path with spaces
/// (`/opt/My Tools/agent`), a `{home}` path and a command with embedded args
/// (`claude --foo`, one executable literally named that) resolve the same
/// here, in `doctor` and in `mx config`, and in the hint below.
/// `None` when nothing is left, which callers read as "not known to be
/// present" rather than a failure.
pub(crate) fn harness_binary(harness: &crate::config::Harness, root: &Path) -> Option<String> {
    let machine = MachineVars::new();
    let vars = launch_vars(
        &harness.name,
        "",
        "",
        "",
        "",
        "",
        root.to_str().unwrap_or(""),
        "",
        "",
        &[],
        &machine,
        "",
        "",
    );
    let bin = crate::config::expand(harness.command.trim(), &vars);
    (!bin.is_empty()).then_some(bin)
}

/// Turn a pane shell's "command not found" into the mx-level error a user can
/// act on. The raw text names a shell and a line number; it does not name the
/// harness that was resolved or the harnesses that are installed.
pub(crate) fn missing_harness_hint(
    error: &str,
    harness: &crate::config::Harness,
    root: &Path,
    available: &[String],
) -> Option<String> {
    // The shell names the expanded command spawn actually ran, as one word:
    // match that whole string, so a spaced path or embedded args converge
    // with `doctor` instead of matching on a first token spawn never runs.
    let binary = harness_binary(harness, root)?;
    // dash writes `sh: 1: claude: not found`, the other shells
    // `command not found` before or after the name.
    let missing = error.contains(&format!(" {binary}: not found"))
        || (error.contains("command not found") && error.contains(&binary));
    if !missing {
        return None;
    }
    let available = if available.is_empty() {
        "none configured".to_string()
    } else {
        available.join(", ")
    };
    Some(format!(
        "harness `{}` is not installed: `{}` was not found on PATH (available: {}); install it or pass --harness",
        display_safe(&harness.name, false),
        display_safe(&binary, false),
        display_safe(&available, false)
    ))
}

/// Resolve and canonicalise a working directory a worker will run in.
///
/// Shared by `spawn` and `spawn_team` so a missing or unresolvable directory
/// is reported the same way whether one worker or a whole team asked for it.
pub(crate) fn resolve_working_dir(dir: &Path) -> Result<PathBuf, String> {
    if !dir.is_dir() {
        return Err(format!(
            "working directory does not exist: {}",
            display_safe(&dir.display().to_string(), false)
        ));
    }
    let resolved = dir.canonicalize().map_err(|e| {
        format!(
            "cannot resolve working directory: {}",
            display_safe(&e.to_string(), false)
        )
    })?;
    // A record stores `dir` as a JSON string, so a path that is not valid UTF-8
    // cannot survive the round trip: it would be written lossily and read back
    // as a different directory, which the next restart reports as "working
    // directory no longer exists". Refuse it at spawn, where the user can act
    // on it, instead of corrupting the record.
    if resolved.to_str().is_none() {
        return Err(format!(
            "working directory is not valid UTF-8, which a worker record cannot store: {}",
            resolved.display()
        ));
    }
    Ok(resolved)
}

/// Whether the harness executable is present on this machine. A harness name
/// that only exists in config is not enough: opening it must actually run
/// something, and the dashboard picker uses this to hide missing harnesses.
pub(crate) fn harness_installed(harness: &crate::config::Harness, root: &Path) -> bool {
    harness_binary(harness, root).is_some_and(|b| crate::util::which(&b).is_some())
}

/// Refuse a harness whose executable is not installed on this machine.
///
/// Checked before any record is written, session created or live harness
/// stopped, so a missing binary fails at preflight with an actionable message
/// instead of leaving an empty tmux pane behind.
pub(crate) fn ensure_harness_installed(
    cfg: &Config,
    harness: &crate::config::Harness,
    root: &Path,
) -> Result<(), String> {
    let Some(binary) = harness_binary(harness, root) else {
        return Err(format!(
            "harness `{}` has no command configured; set command = \"...\" in its [harnesses.{}] table",
            display_safe(&harness.name, false),
            display_safe(&harness.name, false)
        ));
    };
    if crate::util::which(&binary).is_some() {
        return Ok(());
    }
    let installed: Vec<String> = cfg
        .enabled_harnesses()
        .filter(|h| harness_installed(h, root))
        .map(|h| display_safe(&h.name, false))
        .collect();
    let available = if installed.is_empty() {
        "none configured".to_string()
    } else {
        installed.join(", ")
    };
    Err(format!(
        "harness `{}` is not installed: `{}` was not found on PATH (installed: {}); install it or pass --harness",
        display_safe(&harness.name, false),
        display_safe(&binary, false),
        display_safe(&available, false)
    ))
}

/// Resolve the harness, refuse one whose binary is missing, and reject a model
/// request it cannot carry on its command line.
pub(crate) fn resolve_harness<'a>(
    cfg: &'a Config,
    name: &str,
    model: &str,
    root: &Path,
) -> Result<&'a crate::config::Harness, String> {
    let harness = cfg.harness(name).ok_or_else(|| {
        format!(
            "unknown harness `{}` (available: {})",
            display_safe(name, false),
            cfg.enabled_harnesses()
                .map(|h| display_safe(&h.name, false))
                .collect::<Vec<_>>()
                .join(", ")
        )
    })?;
    if let Some(why) = harness.unusable() {
        return Err(why);
    }
    if !model.trim().is_empty() && harness.model_args.is_empty() {
        return Err(format!(
            "harness `{}` takes no model on its command line; add model_args = [\"--model\", \"{{model}}\"] to its [harnesses.{}] table, or drop --model",
            display_safe(&harness.name, false),
            display_safe(&harness.name, false)
        ));
    }
    ensure_harness_installed(cfg, harness, root)?;
    Ok(harness)
}

/// Resolve the orchestrator, parent and depth for this spawn, enforcing the
/// nesting limit. Returns `(orchestrator, parent, depth)`.
pub(crate) fn resolve_lineage(
    cfg: &Config,
    tmux: &Tmux,
    request: &SpawnRequest,
    name: &str,
    existing: &[Worker],
) -> Result<(String, String, usize), String> {
    let orchestrator = request
        .orchestrator
        .clone()
        .filter(|o| !o.trim().is_empty())
        .unwrap_or_else(|| orchestrator_session_among(cfg, tmux, existing));
    let parent = request_parent(request, name);
    // Depth is only meaningful for agents spawned by another agent; a direct
    // spawn from the orchestrator is depth 0.
    let depth = if parent.is_empty() {
        0
    } else {
        depth_in(existing, &parent) + 1
    };
    if depth > cfg.general.max_depth {
        return Err(format!(
            "worker nesting limit reached (max_depth = {}); ask the orchestrator to spawn this task",
            cfg.general.max_depth
        ));
    }
    Ok((orchestrator, parent, depth))
}

/// Resolve the objective slug and its document.
///
/// The objective is a slug in the record and a document in the brief. Read it
/// once here: `config::brief` is a pure function, and the file may not exist
/// yet when a parent names an objective it has not written down.
pub(crate) fn resolve_objective(root: &Path, objective: &str) -> (String, String) {
    let objective_slug = crate::objective::slug(objective);
    let objective_slug = if objective.trim().is_empty() {
        String::new()
    } else {
        objective_slug
    };
    let objective_doc = if objective_slug.is_empty() {
        String::new()
    } else {
        crate::objective::read(root, &objective_slug).unwrap_or_default()
    };
    (objective_slug, objective_doc)
}

/// Build the brief text injected into the worker's environment and prompt.
#[expect(
    clippy::too_many_arguments,
    reason = "the launch argument list is the tmux/env contract; a struct would only move the names one screen away"
)]
pub(crate) fn build_brief(
    cfg: &Config,
    name: &str,
    task: &str,
    dir: &Path,
    session: &str,
    orchestrator: &str,
    parent: &str,
    root: &Path,
    objective_slug: &str,
    objective_doc: &str,
    machine: &MachineVars,
) -> String {
    if !cfg.general.brief {
        return String::new();
    }
    let base = crate::config::brief(&launch_vars(
        name,
        task,
        dir.to_str().unwrap_or(""),
        session,
        orchestrator,
        parent,
        root.to_str().unwrap_or(""),
        "",
        "",
        &[],
        // The spawn's own machine values, not a second literal set: a
        // brief line using `{home}` must expand exactly as the command
        // built beside it.
        machine,
        objective_slug,
        objective_doc,
    ));
    if cfg.general.brief_extra.trim().is_empty() {
        base
    } else {
        format!(
            "{}\nAdditional project instructions:\n{}\n",
            base,
            cfg.general.brief_extra.trim()
        )
    }
}

/// Build the environment list handed to `tmux new-session`. The order is the
/// contract the fake-tmux tests pin.
#[expect(
    clippy::too_many_arguments,
    reason = "the launch argument list is the tmux/env contract; a struct would only move the names one screen away"
)]
pub(crate) fn build_envs(
    name: &str,
    session: &str,
    orchestrator: &str,
    root: &Path,
    parent: &str,
    depth: usize,
    brief_text: &str,
    socket: &str,
) -> Vec<(String, String)> {
    vec![
        ("MX_AGENT".to_string(), name.to_string()),
        // A child session of the harness can lose MX_AGENT; MX_WORKER gives
        // such a process a stable name to fall back on.
        ("MX_WORKER".to_string(), name.to_string()),
        ("MX_AGENT_SESSION".to_string(), session.to_string()),
        ("MX_ORCHESTRATOR".to_string(), orchestrator.to_string()),
        ("MX_PROJECT".to_string(), root.display().to_string()),
        ("MX_PARENT".to_string(), parent.to_string()),
        ("MX_DEPTH".to_string(), depth.to_string()),
        // The brief as text, for a harness or child process that reads it from
        // the environment instead of argv.
        ("MX_BRIEF".to_string(), brief_text.to_string()),
        (
            "MX_BIN".to_string(),
            crate::util::mx_binary().display().to_string(),
        ),
        // Keep nested mx calls on the same tmux server as their parent.
        ("MX_TMUX_SOCKET".to_string(), socket.to_string()),
    ]
}

/// Build the worker record written to the registry before the session exists.
#[expect(
    clippy::too_many_arguments,
    reason = "the launch argument list is the tmux/env contract; a struct would only move the names one screen away"
)]
pub(crate) fn build_record(
    request: &SpawnRequest,
    name: &str,
    harness_name: &str,
    task: &str,
    dir: &Path,
    session: &str,
    orchestrator: &str,
    parent: &str,
    depth: usize,
    socket: &str,
    objective_slug: &str,
    now: u64,
) -> Worker {
    // A freshly restarted harness needs the user (or a new prompt); the old
    // `done` status must not survive the restart.
    let status = if task.is_empty() {
        "waiting"
    } else {
        "running"
    };
    Worker {
        name: name.into(),
        harness: harness_name.into(),
        task: task.into(),
        dir: dir.into(),
        session: session.into(),
        // `None` is a birth: a fresh spawn or an explicit restart, which mints
        // the token that tells a same-second successor from its predecessor.
        // `Some("")` is a legacy record (written before tokens existed) being
        // rewritten under the same incarnation by approve/restore; minting there
        // changed the record's identity mid-flight, and `same_incarnation`
        // treats a token/legacy pair as two different workers, so a `wait` in
        // flight reported a respawn that never happened.
        incarnation: match request.incarnation.as_deref() {
            Some(token) => token.into(),
            None => crate::registry::new_incarnation_token(),
        },
        created: request.created.unwrap_or(now),
        updated: now,
        status: status.into(),
        orchestrator: orchestrator.into(),
        parent: parent.into(),
        depth,
        socket: socket.into(),
        objective: objective_slug.into(),
        model: request.model.trim().into(),
        launch: crate::registry::Launch::default(),
        // Not in the record: a freshly spawned worker has not been judged yet.
        health: Health::Unknown,
        last_output_secs: None,
        turn_failures: 0,
        turn_retry_at: None,
        idle: false,
    }
}
/// The parent a request records, with a self-reference normalized to none.
///
/// Both the spawn body and the spawn hook need it, and the hook runs before
/// the registry lock, so the rule lives here instead of twice.
pub(crate) fn request_parent(request: &SpawnRequest, name: &str) -> String {
    let parent = infer_parent(request.parent.as_deref());
    if parent == name {
        String::new()
    } else {
        parent
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_missing_harness_binary_names_the_harness_and_alternatives() {
        let cfg = Config::default();
        let harness = cfg.harness("claude").expect("claude is built in");
        let available: Vec<String> = cfg.harnesses.iter().map(|h| h.name.clone()).collect();
        let root = Path::new("/tmp");
        let shell = "harness exited immediately in `mx-agent-1`: zsh:1: command not found: claude";
        let hint = missing_harness_hint(shell, harness, root, &available).expect("a hint");
        assert!(hint.contains("harness `claude` is not installed"), "{hint}");
        assert!(hint.contains("available:"), "{hint}");
        assert!(hint.contains("omp"), "{hint}");
        // A different failure keeps its raw text: only the missing-binary case
        // is rewritten.
        assert!(missing_harness_hint("pane died", harness, root, &available).is_none());
        // dash, which `/bin/sh` is on Debian.
        let dash = "harness exited immediately in `mx-agent-1`: /bin/sh: 1: claude: not found";
        assert!(missing_harness_hint(dash, harness, root, &available).is_some());
        // A shell that names another command is not this harness.
        let other = "zsh:1: command not found: codex";
        assert!(missing_harness_hint(other, harness, root, &available).is_none());
    }

    /// P3-A: `build_record` mints a fresh incarnation token for a new
    /// spawn/restart, and preserves the token a resume/restore/approve
    /// relaunch asks it to keep.
    #[test]
    fn build_record_mints_a_token_unless_one_is_preserved() {
        let root = Path::new("/tmp");
        let make = |request: &SpawnRequest| {
            build_record(
                request, "w", "claude", "task", root, "mx-w", "", "", 0, "", "", 100,
            )
        };
        let minted = make(&SpawnRequest::default());
        assert_eq!(minted.incarnation.len(), 32, "fresh spawn mints a token");
        let minted_again = make(&SpawnRequest::default());
        assert_ne!(minted.incarnation, minted_again.incarnation);

        let preserved = make(&SpawnRequest {
            incarnation: Some("0123456789abcdef0123456789abcdef".to_string()),
            ..Default::default()
        });
        assert_eq!(
            &*preserved.incarnation, "0123456789abcdef0123456789abcdef",
            "a preserved token survives the relaunch"
        );
    }

    /// A brief and the command line built beside it must expand
    /// `{home}`/`{uid}`/`{runtime}` from the same `MachineVars`. They used to
    /// be two literals — the brief carried `home: ""`, the command the real
    /// path — so a `{home}` line in a brief would have stayed literal while
    /// the command it describes carried the path.
    #[test]
    fn the_brief_and_the_command_share_one_set_of_machine_placeholders() {
        let machine = MachineVars::new();
        // Built the two ways the launch builds them: the brief's Vars leaves
        // the worker-scoped fields that a brief does not use empty.
        let brief_vars = launch_vars(
            "w",
            "",
            "",
            "mx-w",
            "",
            "",
            "/tmp",
            "",
            "",
            &[],
            &machine,
            "",
            "",
        );
        let command_vars = launch_vars(
            "w",
            "task",
            "/tmp",
            "mx-w",
            "mx-main",
            "",
            "/tmp",
            "brief",
            "m",
            &[],
            &machine,
            "objective",
            "doc",
        );
        for template in [
            "{home}",
            "{uid}",
            "{runtime}",
            "{root}",
            "{home}/{uid}/{runtime}",
        ] {
            assert_eq!(
                crate::config::expand(template, &brief_vars),
                crate::config::expand(template, &command_vars),
                "{template} must come from one MachineVars"
            );
        }
        // The behaviour, not the shape: the real values reach the brief's
        // side, which is what the empty literals used to hide.
        assert_eq!(crate::config::expand("{home}", &brief_vars), machine.home);
        assert_eq!(crate::config::expand("{uid}", &brief_vars), machine.uid);
        assert_eq!(
            crate::config::expand("{runtime}", &brief_vars),
            machine.runtime
        );
        assert!(!crate::config::expand("{uid}", &brief_vars).is_empty());
    }

    /// The hint matches the expanded command as ONE executable, the way spawn
    /// runs it: a first-token match would name `/opt/My` for a spaced path
    /// and `claude` for `claude --foo`, neither of which is what the shell
    /// ran — the same false readings `doctor` used to give.
    #[test]
    fn the_missing_hint_matches_the_whole_expanded_command() {
        let cfg = Config::default();
        let available = vec!["claude".to_string()];
        let root = Path::new("/tmp");

        let mut spaced = cfg.harness("claude").expect("claude is built in").clone();
        spaced.command = "/opt/My Tools/agent".to_string();
        let shell = "zsh:1: command not found: /opt/My Tools/agent";
        let hint = missing_harness_hint(shell, &spaced, root, &available).expect("a hint");
        assert!(hint.contains("`/opt/My Tools/agent`"), "{hint}");
        // Naming only the first token of that path is not this harness.
        let partial = "zsh:1: command not found: /opt/My";
        assert!(missing_harness_hint(partial, &spaced, root, &available).is_none());

        let mut embedded = spaced.clone();
        embedded.command = "claude --foo".to_string();
        let shell = "zsh:1: command not found: claude --foo";
        let hint = missing_harness_hint(shell, &embedded, root, &available).expect("a hint");
        assert!(hint.contains("`claude --foo`"), "{hint}");
        let bare = "zsh:1: command not found: claude";
        assert!(missing_harness_hint(bare, &embedded, root, &available).is_none());
    }
}
