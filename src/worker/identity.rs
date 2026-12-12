use crate::config::Config;
use crate::registry::Worker;
use crate::tmux::Tmux;
use crate::util::{display_safe, random_id, truncate_slug};
use std::env;
use std::path::Path;

pub(crate) fn generate_name() -> String {
    format!("worker-{}", random_id())
}

/// Depth derived from the `parent` links, so it stays correct even for
/// records written before `depth` existed. Takes an already listed registry:
/// a spawn lists it once and derives the session-occupant check, the
/// orchestrator and this from the same pass.
pub(crate) fn depth_in(agents: &[Worker], name: &str) -> usize {
    let mut depth = 0;
    let mut current = name.to_string();
    // Track visited names, not just self-loops: a legacy or hand-edited
    // record can form a two-node cycle and would otherwise count to the cap.
    let mut seen = std::collections::HashSet::new();
    while seen.insert(current.clone()) {
        let Some(agent) = agents.iter().find(|a| *a.name == current) else {
            break;
        };
        if agent.parent.is_empty() {
            break;
        }
        depth += 1;
        current = agent.parent.to_string();
    }
    depth
}

pub(crate) fn session_name(cfg: &Config, slug: &str) -> String {
    format!("{}{}", cfg.general.session_prefix, slug)
}

/// Resolve the tmux server a worker actually lives on. Only `open` used to do
/// this, so kill/restart/restore/send/wait looked on the current project
/// server and reported pre-migration workers as gone.
pub(crate) fn tmux_for(worker: &Worker) -> Tmux {
    Tmux::for_record(&worker.socket)
}

/// The socket a worker lives on, as a borrow. Same resolution as
/// [`tmux_for`] (empty is the pre-migration `default` server), but without the
/// `String` a `Tmux` allocates: the status tick reads this three times per
/// worker and only needs the name.
pub(crate) fn socket_ref(worker: &Worker) -> &str {
    let socket = worker.socket.trim();
    if socket.is_empty() {
        "default"
    } else {
        socket
    }
}

/// Statuses that must not be overwritten by a refresh or counted as pending.
///
/// `denied` is terminal because a refused request never starts: a `wait` that
/// counted it as pending would block for the whole timeout on a worker that
/// will never run.
pub(crate) fn is_terminal_status(status: &str) -> bool {
    matches!(status, "killed" | "done" | "error" | "paused" | "denied")
}

/// Terminal statuses plus the synthesized `exited` state.
pub(crate) fn is_finished_status(status: &str) -> bool {
    is_terminal_status(status) || status == "exited"
}
/// Session slugs must stay unique after truncation, otherwise two distinct
/// agent names silently map to the same tmux session.
pub(crate) fn session_slug(name: &str, max: usize) -> String {
    let slug = truncate_slug(name, max);
    let plain = crate::util::slugify(name);
    // Two collisions exist. Truncation is the obvious one. The other is a
    // name that slugify cannot represent at all: it falls back to the
    // literal "worker", so "日本" and "中国" would share one tmux
    // session. Hash only in that degenerate case, never for an accent that
    // folds cleanly ("café" must keep the session "mx-cafe" it has always
    // had, or a restart would orphan its OMP conversation directory).
    let degenerate = plain == "worker" && !name.eq_ignore_ascii_case("worker");
    if degenerate || slug.chars().count() < plain.chars().count() {
        let hash = crate::util::fnv1a(name) as u32;
        format!("{}-{:04x}", slug, (hash >> 16) as u16)
    } else {
        slug
    }
}

/// Reject a worker name that cannot become a record and a tmux session.
///
/// Split out of `spawn` so a team can be checked in full before any of it is
/// created: a name that fails here must fail before the first tmux session
/// exists, because a session cannot be rolled back.
pub(crate) fn check_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("worker name cannot be empty".to_string());
    }
    if name.chars().count() > 48 {
        return Err("worker name is too long (max 48 characters)".to_string());
    }
    if let Some(bad) = name
        .chars()
        .find(|c| !(c.is_alphanumeric() || matches!(c, ' ' | '_' | '-' | '.' | ':' | '/' | '@')))
    {
        return Err(format!(
            "invalid character `{}` in worker name; use letters, digits, space, _ - . : / @",
            bad.escape_default()
        ));
    }
    Ok(())
}

/// The error every surface gives for a worker name with no record. One
/// helper keeps `restart`, `kill` and `send_as` from drifting apart.
pub(crate) fn unknown_worker_error(name: &str) -> String {
    format!("worker `{}` does not exist", display_safe(name, false))
}

/// The error `wait` gives for requested names that never resolved.
pub(crate) fn unknown_wait_error(unknown: &[String]) -> String {
    format!(
        "unknown worker `{}`",
        unknown
            .iter()
            .map(|n| display_safe(n, false))
            .collect::<Vec<_>>()
            .join(", ")
    )
}

/// How a [`Caller::Worker`] was resolved. `Pane` is the durable link (the
/// controlling tty matched a tmux pane whose session has a record);
/// `EnvFallback` is only constructed for a no-tty process whose claimed
/// env name has a record (see [`Caller::effective_worker_name`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CallerVia {
    Pane,
    EnvFallback,
}

/// The caller driving this process, resolved without trusting its
/// environment (SPEC-02).
///
/// A worker can unset `MX_AGENT`, `MX_WORKER`, `TMUX_PANE` and
/// `MX_TMUX_SOCKET`; an unset identity used to look like the orchestrator and
/// lift every tool gate. The tmux pane is the durable link: the harness runs
/// on a pty, and `/proc/self/stat` still names that pty after every variable
/// is gone. So the controlling tty is looked up across the tmux servers of
/// this user, then its session is matched against a record.
///
/// The environment is only a fallback for a process with no controlling tty
/// (a pipe, a non-Linux host): there the pane cannot be identified at all,
/// and a claimed name only becomes a worker once a record backs it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Caller {
    /// Worker resolved by its pane, or (via `EnvFallback`) by a no-tty env
    /// name that a record backs.
    Worker { name: String, via: CallerVia },
    /// Controlling tty present, no pane matches: a plain human terminal,
    /// the dashboard. The environment is ignored even if it names a worker.
    Orchestrator,
    /// The controlling tty matches a tmux pane, but no record carries that
    /// session (record deleted, registry unreadable). Positive proof of
    /// belonging to a worker pane, with no invocable name: restricted to
    /// nothing, never the orchestrator (ID-03).
    ///
    /// Also the fail-closed form when tmux enumeration itself fails (socket
    /// dir absent or unreadable under a trapped `TMPDIR`, `tmux` missing or
    /// failing): no pane could be identified at all, so `session` is empty.
    /// A failed enumeration is never `Orchestrator` - that would turn
    /// "could not look" into `all()` for a worker pane that hid its server.
    PaneWithoutRecord { tty: String, session: String },
    /// No controlling tty. `env_name` is a *claimed* name
    /// (`MX_AGENT`, else `MX_WORKER`), not yet a resolved worker: it only
    /// becomes effective after a record lookup.
    NoTty { env_name: Option<String> },
}

impl Caller {
    /// The name this caller claims, if any. A claimed name is not a resolved
    /// worker: `NoTty { env_name: Some(..) }` still needs a record lookup
    /// before it may act (see [`Caller::effective_worker_name`]).
    pub(crate) fn claimed_name(&self) -> Option<&str> {
        match self {
            Caller::Worker { name, .. } => Some(name),
            Caller::NoTty { env_name } => env_name.as_deref(),
            Caller::Orchestrator | Caller::PaneWithoutRecord { .. } => None,
        }
    }

    /// The worker this caller *is*, once a record backs the claim: a pane
    /// worker, or a no-tty claimed name with a record (`EnvFallback`).
    /// `None` for the orchestrator, a pane without a record, a claimed
    /// name with no record, and a no-tty process with no claim.
    pub(crate) fn effective_worker_name(&self, root: &Path) -> Option<String> {
        match self.resolved_worker(root) {
            Some(Caller::Worker { name, .. }) => Some(name),
            _ => None,
        }
    }

    /// The resolved worker form of this caller, applying the SPEC-02
    /// conversion: a pane worker as-is, or a no-tty claimed name a record
    /// backs as `Worker { via: EnvFallback }`. `resolve_caller` never
    /// returns the `EnvFallback` form directly; this conversion is where
    /// it is made (policy and spawn-parent resolution).
    pub(crate) fn resolved_worker(&self, root: &Path) -> Option<Caller> {
        match self {
            Caller::Worker { .. } => Some(self.clone()),
            Caller::NoTty { env_name: Some(name) } => {
                match crate::registry::find(root, name) {
                    Ok(Some(_)) => Some(Caller::Worker {
                        name: name.clone(),
                        via: CallerVia::EnvFallback,
                    }),
                    _ => None,
                }
            }
            Caller::Orchestrator
            | Caller::PaneWithoutRecord { .. }
            | Caller::NoTty { env_name: None } => None,
        }
    }

    /// True for the DEC-C unresolved case: no controlling tty and no env
    /// claim. Such a caller is treated as the orchestrator, but never
    /// silently (ID-04): mutations carry a warning.
    pub(crate) fn is_unresolved_no_tty(&self) -> bool {
        matches!(self, Caller::NoTty { env_name: None })
    }

    /// The parent to record for a worker this caller spawns (single or
    /// team), as `SpawnRequest.parent`'s `Some(..)` value: the resolved
    /// caller's own name, or `""` for an explicit root. The environment
    /// decides the parent only in the no-tty fallback, and only when a
    /// record backs the claimed name (ID-01/ID-02).
    pub(crate) fn spawn_parent(&self, root: &Path) -> Result<String, String> {
        if let Some(Caller::Worker { name, .. }) = self.resolved_worker(root) {
            return Ok(name);
        }
        match self {
            Caller::Worker { .. } => unreachable!("a pane worker always resolves to itself"),
            Caller::Orchestrator | Caller::NoTty { env_name: None } => Ok(String::new()),
            Caller::PaneWithoutRecord { tty, session } if session.is_empty() => Err(format!(
                "cannot spawn: this process's tmux pane could not be identified (tmux enumeration failed, tty `{}`); it is restricted to no tools",
                display_safe(tty, false)
            )),
            Caller::PaneWithoutRecord { tty, session } => Err(format!(
                "cannot spawn: this process runs on tmux pane `{}` (tty `{}`) but no worker record exists for that session; it is restricted to no tools",
                display_safe(session, false),
                display_safe(tty, false)
            )),
            Caller::NoTty { env_name: Some(name) } => Err(format!(
                "cannot spawn: worker `{}` named by the environment has no worker record; it is restricted to no tools",
                display_safe(name, false)
            )),
        }
    }
}

/// The single policy resolution shared by the CLI gate and the MCP server
/// (SPEC-02 §4): a resolved worker (pane, or env fallback backed by a
/// record) takes its record's policy (`mx_tools: None` keeps the historical
/// unrestricted behaviour); a claimed name with no record and a pane
/// without a record are restricted to *nothing*; the orchestrator and the
/// warned no-tty unresolved caller are unrestricted.
pub(crate) fn policy_for_caller(root: &Path, caller: &Caller) -> crate::policy::ToolPolicy {
    let from_record = |name: &str| match crate::registry::find(root, name) {
        Ok(Some(record)) => record.mx_tools.map_or_else(
            crate::policy::ToolPolicy::all,
            crate::policy::ToolPolicy::from_names,
        ),
        // A record that exists but cannot be read must not widen the
        // policy, and a record deleted while the worker still runs denies
        // everything.
        _ => crate::policy::ToolPolicy::from_names(Vec::<String>::new()),
    };
    // One record read per call. The env-fallback claim used to go through
    // `resolved_worker` (which reads the record to prove the claim) and then
    // through `from_record` (which read the same record again): two listings
    // of the same name for one decision. The outcome is identical - a claim
    // the record does not back is denied by the very same miss - so the
    // name goes straight to the one read that decides the policy.
    match caller {
        Caller::Worker { name, .. } => from_record(name),
        // A claimed name no record backs: restricted to nothing.
        Caller::NoTty { env_name: Some(name) } => from_record(name),
        Caller::PaneWithoutRecord { .. } => {
            crate::policy::ToolPolicy::from_names(Vec::<String>::new())
        }
        Caller::Orchestrator | Caller::NoTty { env_name: None } => {
            crate::policy::ToolPolicy::all()
        }
    }
}

/// Resolve the caller of this process (SPEC-02 §3). The first pane whose
/// tty matches the controlling tty decides: a record for its session makes
/// a pane worker, no record makes [`Caller::PaneWithoutRecord`] and stops
/// (never a fall-through to the environment or to the orchestrator), and
/// no pane match at all *after a completed enumeration* makes the
/// orchestrator (the plain human terminal). A failed enumeration - socket
/// dir unreadable, `tmux` missing or failing - makes the restricted
/// `PaneWithoutRecord { session: "" }` instead: "could not look" must not
/// read as "looked, and no pane is mine". Only a process with no
/// controlling tty consults the environment, and then only as a claim.
pub(crate) fn resolve_caller(root: &Path) -> Caller {
    if let Some(tty) = controlling_tty() {
        return match caller_from_pane_tty(root, &tty) {
            PaneLookup::Worker(name) => Caller::Worker {
                name,
                via: CallerVia::Pane,
            },
            PaneLookup::WithoutRecord(session) => {
                Caller::PaneWithoutRecord { tty, session }
            }
            PaneLookup::EnumerationFailed(reason) => {
                warn_enumeration_failed_once(&reason);
                Caller::PaneWithoutRecord {
                    tty,
                    session: String::new(),
                }
            }
            PaneLookup::NoMatch => Caller::Orchestrator,
        };
    }
    Caller::NoTty {
        env_name: env_nonempty("MX_AGENT").or_else(|| env_nonempty("MX_WORKER")),
    }
}

/// Legacy claimed-name view of [`resolve_caller`], kept for consumers not
/// yet migrated to `Caller` (the self-kill guard, message append): a pane
/// worker or a no-tty claimed name, else `None`. New policy and lineage
/// code must use `resolve_caller`: this wrapper cannot tell a pane without
/// a record from the orchestrator.
pub(crate) fn caller_identity(root: &Path) -> Option<String> {
    match resolve_caller(root) {
        Caller::Worker { name, .. } => Some(name),
        Caller::NoTty { env_name } => env_name,
        Caller::Orchestrator | Caller::PaneWithoutRecord { .. } => None,
    }
}

pub(crate) fn env_nonempty(key: &str) -> Option<String> {
    env::var(key)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// Total pane resolution for one controlling tty: the first pane (on the
/// `MX_TMUX_SOCKET` server first, then on every server in the socket dir)
/// whose tty matches decides, record or no record. `NoMatch` is only for a
/// completed enumeration with no matching pane; any enumeration failure is
/// `EnumerationFailed` (first reason kept), never silently dropped.
enum PaneLookup {
    Worker(String),
    WithoutRecord(String),
    EnumerationFailed(String),
    NoMatch,
}

/// Warn once per process that caller identity could not be resolved by
/// enumeration. `resolve_caller` runs several times per command (policy
/// gate, then the command itself), so an unwarned failure would repeat.
fn warn_enumeration_failed_once(reason: &str) {
    static WARNED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    if WARNED.set(()).is_ok() {
        crate::log::warning(
            "identity",
            &format!(
                "cannot enumerate tmux panes to identify the caller ({}); restricted to no tools, never the orchestrator",
                display_safe(reason, false)
            ),
        );
    }
}

fn caller_from_pane_tty(root: &Path, tty: &str) -> PaneLookup {
    // Fast path: `MX_TMUX_SOCKET` only picks which server to ask; the caller is
    // matched by its controlling tty, never by the `TMUX_PANE` it exports. A
    // restricted worker could otherwise read `list-panes -a`, point `TMUX_PANE`
    // at a sibling's pane and borrow that sibling's identity - and so its
    // policy. The controlling tty is the durable link a process cannot fake, so
    // a pane is trusted only when its tty is the caller's own. No match falls
    // through to the slow path below, but a match without a record is final:
    // the caller runs on a worker pane, so it is never the orchestrator.
    //
    // Enumeration failures are accumulated, not swallowed: a trapped
    // `TMPDIR` (absent/unreadable socket dir), a `PATH` without `tmux`, or
    // a wedged server all used to read as "no match" and resolve to the
    // orchestrator (`all()`). Only a match short-circuits - it is positive
    // proof of the caller's pane - every other outcome keeps the first
    // failure reason and fails closed.
    let mut failure: Option<String> = None;
    let mut note_failure = |reason: String| {
        if failure.is_none() {
            failure = Some(reason);
        }
    };
    let scan = |panes: &[(String, String)]| {
        panes
            .iter()
            .find(|(pane_tty, _)| pane_tty == tty)
            .map(|(_, session)| match worker_for_session(root, session) {
                Some(name) => PaneLookup::Worker(name),
                None => PaneLookup::WithoutRecord(session.clone()),
            })
    };
    if let Some(socket) = env_nonempty("MX_TMUX_SOCKET") {
        match Tmux::new(&socket).pane_ttys_state() {
            Ok(panes) => {
                if let Some(found) = scan(&panes) {
                    return found;
                }
            }
            Err(err) => note_failure(format!(
                "tmux server `{}`: {}",
                display_safe(&socket, false),
                display_safe(&err, false)
            )),
        }
    }
    let dir = crate::util::socket_dir();
    match std::fs::read_dir(&dir) {
        Err(err) => note_failure(format!(
            "cannot list tmux socket dir `{}`: {}",
            display_safe(&dir.to_string_lossy(), false),
            display_safe(&err.to_string(), false)
        )),
        Ok(entries) => {
            for entry in entries {
                let entry = match entry {
                    Ok(entry) => entry,
                    Err(err) => {
                        note_failure(format!(
                            "cannot read tmux socket dir `{}`: {}",
                            display_safe(&dir.to_string_lossy(), false),
                            display_safe(&err.to_string(), false)
                        ));
                        continue;
                    }
                };
                let Some(socket) = entry.file_name().to_str().map(str::to_string) else {
                    note_failure(format!(
                        "tmux socket dir `{}` holds a non-UTF8 socket name",
                        display_safe(&dir.to_string_lossy(), false)
                    ));
                    continue;
                };
                match Tmux::new(&socket).pane_ttys_state() {
                    Ok(panes) => {
                        if let Some(found) = scan(&panes) {
                            return found;
                        }
                    }
                    Err(err) => note_failure(format!(
                        "tmux server `{}`: {}",
                        display_safe(&socket, false),
                        display_safe(&err, false)
                    )),
                }
            }
        }
    }
    match failure {
        Some(reason) => PaneLookup::EnumerationFailed(reason),
        None => PaneLookup::NoMatch,
    }
}

#[cfg(test)]
pub(crate) fn caller_from_pane_or_tty(root: &Path) -> Option<String> {
    controlling_tty()?;
    match resolve_caller(root) {
        Caller::Worker { name, .. } => Some(name),
        _ => None,
    }
}

pub(crate) fn worker_for_session(root: &Path, session: &str) -> Option<String> {
    crate::registry::list(root)
        .ok()?
        .into_iter()
        .find(|w| *w.session == *session)
        .map(|w| w.name.to_string())
}

/// The pty this process is attached to, from `/proc/self/stat`.
///
/// Field 7 is the controlling terminal's device number in Linux `dev_t`
/// encoding. Only a Unix98 pty (`/dev/pts/N`, major 136) can be a tmux pane;
/// a process with no controlling terminal reports 0.
pub(crate) fn controlling_tty() -> Option<String> {
    let stat = std::fs::read_to_string("/proc/self/stat").ok()?;
    // The comm field is parenthesised and may contain spaces or `)`, so the
    // fields after it start only at the last `) `.
    let rest = stat.rsplit_once(") ")?.1;
    let tty_nr: u32 = rest.split_whitespace().nth(4)?.parse().ok()?;
    if tty_nr == 0 {
        return None;
    }
    let major = (tty_nr >> 8) & 0xfff;
    let minor = (tty_nr & 0xff) | ((tty_nr >> 12) & 0xfff00);
    if major == 136 {
        Some(format!("/dev/pts/{minor}"))
    } else {
        None
    }
}

/// Work out the parent of a worker that did not name one explicitly.
///
/// `Some("")` is an explicit root: restore and restart pass the saved parent
/// verbatim, and falling back to the environment there turned a root record
/// into a child of the restoring worker, creating a cycle. Only an absent
/// parent means "infer it from the environment". That inference is legacy
/// plumbing for the internal restart/restore paths: the spawn surfaces
/// (CLI single/team, MCP) pass `Some(caller.spawn_parent(..))` instead, so
/// the environment alone no longer decides a new worker's parent (ID-01/02).
pub(crate) fn infer_parent(requested: Option<&str>) -> String {
    match requested {
        Some(p) => p.trim().to_string(),
        // MX_AGENT is the harness-facing identity and can disappear inside a
        // harness subagent. MX_WORKER is set by mx for exactly that case and
        // remains stable, so a grandchild stays under the worker that
        // actually spawned it instead of being reparented to the root.
        None => env::var("MX_AGENT")
            .ok()
            .filter(|p| !p.trim().is_empty())
            .or_else(|| env::var("MX_WORKER").ok().filter(|p| !p.trim().is_empty()))
            .unwrap_or_default(),
    }
}
/// The orchestrator for a spawn that has already listed the registry.
pub(crate) fn orchestrator_session_among(
    cfg: &Config,
    tmux: &Tmux,
    known: &[Worker],
) -> String {
    if !cfg.general.orchestrator_session.trim().is_empty() {
        return cfg.general.orchestrator_session.trim().to_string();
    }
    orchestrator_from_env_or_tmux(cfg, tmux, known)
}

/// The last config the dashboard lookup loaded successfully. A config
/// edited into an invalid state mid-session must not silently revert
/// the orchestrator session (and every worker's parentage) to the
/// compiled default: the dashboard keeps serving the last valid
/// config and warns instead (CF-04).
static LAST_GOOD_CONFIG: std::sync::Mutex<Option<Config>> = std::sync::Mutex::new(None);
/// The load error last warned about, so a broken config warns once per
/// distinct error rather than once per dashboard refresh.
static LAST_CONFIG_ERROR: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// The config for the dashboard lookup: the freshly loaded one on
/// success (remembered as the new last-good), the last valid config
/// — or, before any load succeeded, the default made loud — on
/// failure. Never a silent `unwrap_or_default`.
fn config_or_last_good(result: Result<Config, String>) -> Config {
    match result {
        Ok(cfg) => {
            *LAST_GOOD_CONFIG
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(cfg.clone());
            *LAST_CONFIG_ERROR
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
            cfg
        }
        Err(e) => {
            let last_good = LAST_GOOD_CONFIG
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            let fresh_error = {
                let mut warned = LAST_CONFIG_ERROR
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let fresh = warned.as_deref() != Some(e.as_str());
                if fresh {
                    *warned = Some(e.clone());
                }
                fresh
            };
            if fresh_error {
                crate::log::warning(
                    "config",
                    &format!(
                        "cannot load config for the dashboard orchestrator lookup: {}; {}",
                        display_safe(&e, false),
                        if last_good.is_some() {
                            "keeping the last valid config"
                        } else {
                            "falling back to the default config until a valid load succeeds"
                        }
                    ),
                );
            }
            last_good.unwrap_or_default()
        }
    }
}

pub(crate) fn orchestrator_session_for_tui(tmux: &Tmux, root: &Path) -> String {
    let cfg = config_or_last_good(Config::load(root));
    let listed = crate::registry::list(root).unwrap_or_default();
    orchestrator_session_among(&cfg, tmux, &listed)
}

/// The fallbacks both a spawn and the dashboard share.
pub(crate) fn orchestrator_from_env_or_tmux(
    cfg: &Config,
    tmux: &Tmux,
    known: &[Worker],
) -> String {
    // An agent's env carries the orchestrator it was started from. It is more
    // reliable than the current tmux client session, which is whatever the
    // user happens to be looking at (often the dashboard).
    if let Ok(v) = env::var("MX_ORCHESTRATOR") {
        if !v.trim().is_empty() {
            return v.trim().to_string();
        }
    }
    // `display-message -p '#S'` without an attached client returns the most
    // recently created session: the first worker, from the second spawn on.
    // Recording that as the orchestrator made every later worker a child of
    // its sibling, so only a session mx does not manage may answer here.
    if crate::tmux::inside_tmux() {
        let current = tmux.current_session().unwrap_or_default();
        if !current.is_empty() && !known.iter().any(|a| a.session.as_ref() == current) {
            return current;
        }
    }
    // Outside tmux, `display-message` has no client. With a single session,
    // that session is the obvious home; with several, ask the config instead
    // of guessing.
    unmanaged_session(cfg, tmux, known)
}

pub(crate) fn unmanaged_session(
    cfg: &Config,
    tmux: &Tmux,
    known: &[Worker],
) -> String {
    let prefix = &cfg.general.session_prefix;
    let mut candidates: Vec<String> = tmux
        .sessions()
        .into_iter()
        .filter(|name| {
            !name.starts_with(prefix) && !known.iter().any(|k| k.session.as_ref() == name)
        })
        .collect();
    if candidates.len() == 1 {
        candidates.remove(0)
    } else {
        String::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// CF-04: a config that breaks mid-session must neither silently
    /// reset the configured orchestrator session to the default nor
    /// lose the last valid config the dashboard was using.
    #[test]
    fn tui_config_lookup_keeps_the_last_valid_config_on_a_broken_load() {
        static ENV: Mutex<()> = Mutex::new(());
        let _guard = ENV.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut good = Config::default();
        good.general.orchestrator_session = "main-orch".to_string();
        assert_eq!(
            config_or_last_good(Ok(good)).general.orchestrator_session,
            "main-orch"
        );
        let kept = config_or_last_good(Err("broken config (test)".to_string()));
        assert_eq!(
            kept.general.orchestrator_session, "main-orch",
            "a broken reload must keep the last valid config, not the default"
        );
    }

    #[test]
    fn session_slug_folds_accents_without_hashing() {
        // An accent that folds cleanly keeps the plain session it has always
        // had: hashing it would orphan the OMP conversation directory on the
        // next restart.
        assert_eq!(session_slug("café", 36), "cafe");
        // No hash suffix: the degenerate/truncated branches append `-xxxx`.
        assert!(!session_slug("café", 36).contains('-'));
        // Restart reuses the same session: the name is unchanged, so the slug
        // is stable across calls (spawn and restart both derive it from the
        // name), and it stays distinct from the degenerate `worker` fallback.
        assert_eq!(session_slug("café", 36), session_slug("café", 36));
        assert_ne!(session_slug("café", 36), session_slug("日本", 36));
    }

    /// The slow path (no `MX_TMUX_SOCKET`) walks every socket in the user's
    /// socket dir and matches the caller by its controlling tty. This is the
    /// durable link a restricted worker cannot forge. It only runs when the
    /// process has a controlling pty, so a tty-less runner skips rather than
    /// fails.
    #[test]
    fn the_slow_path_matches_the_callers_tty_across_socket_dirs() {
        use std::os::unix::fs::PermissionsExt;
        static ENV: Mutex<()> = Mutex::new(());
        let _guard = ENV.lock().unwrap();

        let Some(tty) = controlling_tty() else {
            return;
        };

        let root = std::env::temp_dir().join(format!("mx-ident-slow-{}", random_id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join(".mx/workers")).unwrap();
        std::fs::write(
            root.join(".mx/workers/lead.json"),
            r#"{"name":"lead","harness":"omp","task":"x","dir":"/tmp","session":"mx-lead","created":1,"updated":1,"status":"running","orchestrator":"","parent":"","depth":0,"socket":"","mx_tools":null}"#,
        )
        .unwrap();

        // Drop a socket file into the real socket dir so the slow path has an
        // entry to probe. The fake tmux answers for every socket, so the first
        // entry resolves.
        let sock_dir = crate::util::socket_dir();
        std::fs::create_dir_all(&sock_dir).unwrap();
        let sock = sock_dir.join(format!("mx-slow-{}", random_id()));
        std::fs::write(&sock, "").unwrap();

        let bin = root.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let fake = bin.join("tmux");
        let script = format!(
            "#!/bin/sh\nif [ \"$1\" = \"-L\" ]; then shift 2; fi\ncase \"$1\" in\n  list-panes) printf '%s %s\\n' '{tty}' 'mx-lead'; exit 0 ;;\n  *) exit 0 ;;\nesac\n"
        );
        std::fs::write(&fake, script).unwrap();
        let mut perms = std::fs::metadata(&fake).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&fake, perms).unwrap();

        let saved_path = env::var_os("PATH");
        env::set_var(
            "PATH",
            format!(
                "{}:{}",
                bin.display(),
                saved_path
                    .clone()
                    .map_or_default(|p| p.to_string_lossy().into_owned())
            ),
        );
        env::remove_var("MX_TMUX_SOCKET");

        let got = caller_from_pane_or_tty(&root);

        // Same pane, record deleted: the total resolution is the sentinel,
        // not `None`/orchestrator and not a fall-through to the slow path
        // or the environment (ID-03).
        std::fs::remove_file(root.join(".mx/workers/lead.json")).unwrap();
        let without = resolve_caller(&root);
        assert!(
            matches!(&without, Caller::PaneWithoutRecord { session, .. } if session == "mx-lead"),
            "a matched pane with no record must resolve to PaneWithoutRecord: {without:?}"
        );
        assert_eq!(
            without.claimed_name(),
            None,
            "the sentinel claims no invocable name"
        );

        env::remove_var("MX_TMUX_SOCKET");
        match saved_path {
            Some(p) => env::set_var("PATH", p),
            None => env::remove_var("PATH"),
        }
        let _ = std::fs::remove_file(&sock);
        let _ = std::fs::remove_dir_all(&root);

        assert_eq!(
            got.as_deref(),
            Some("lead"),
            "the slow path resolves the caller by its controlling tty"
        );
    }

    /// T1 fail-open regression: a failed tmux enumeration is not "no pane
    /// matches". Red on the base by code reading: `caller_from_pane_tty`
    /// returned `PaneLookup::NoMatch` when the socket dir could not be read
    /// (absent, or under a trapped `TMPDIR` that is a plain file) and when
    /// every `pane_ttys()` probe failed (no `tmux` on `PATH`), and
    /// `NoMatch` becomes `Caller::Orchestrator` (`all()`). The lookup takes
    /// the tty as a parameter, so no controlling tty is needed here.
    #[test]
    fn enumeration_failure_is_not_a_no_match_pane_lookup() {
        static ENV: Mutex<()> = Mutex::new(());
        let _guard = ENV.lock().unwrap_or_else(std::sync::PoisonError::into_inner);

        let root = std::env::temp_dir().join(format!("mx-ident-enum-{}", random_id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join(".mx/workers")).unwrap();
        let tty = "/dev/pts/424242";
        let saved_tmpdir = env::var_os("TMPDIR");
        let saved_path = env::var_os("PATH");
        let saved_socket = env::var_os("MX_TMUX_SOCKET");

        // (a) Socket dir absent: TMPDIR points at a missing directory.
        env::set_var("TMPDIR", root.join("missing-tmpdir"));
        env::remove_var("MX_TMUX_SOCKET");
        let absent = caller_from_pane_tty(&root, tty);

        // (b) Trapped TMPDIR: the socket dir path is a plain file.
        let file_tmp = root.join("tmpdir-file");
        std::fs::write(&file_tmp, "x").unwrap();
        env::set_var("TMPDIR", &file_tmp);
        let file_dir = caller_from_pane_tty(&root, tty);

        // (c) PATH without tmux: a socket dir with one entry whose probe
        // cannot even spawn `tmux`.
        let empty_bin = root.join("empty-bin");
        std::fs::create_dir_all(&empty_bin).unwrap();
        let real_tmp = root.join("real-tmp");
        std::fs::create_dir_all(&real_tmp).unwrap();
        env::set_var("TMPDIR", &real_tmp);
        let sock_dir = crate::util::socket_dir();
        std::fs::create_dir_all(&sock_dir).unwrap();
        std::fs::write(sock_dir.join("fake-sock"), "").unwrap();
        env::set_var("PATH", &empty_bin);
        let no_tmux = caller_from_pane_tty(&root, tty);

        match saved_tmpdir {
            Some(v) => env::set_var("TMPDIR", v),
            None => env::remove_var("TMPDIR"),
        }
        match saved_path {
            Some(v) => env::set_var("PATH", v),
            None => env::remove_var("PATH"),
        }
        match saved_socket {
            Some(v) => env::set_var("MX_TMUX_SOCKET", v),
            None => env::remove_var("MX_TMUX_SOCKET"),
        }
        let _ = std::fs::remove_dir_all(&root);

        for (lookup, what) in [
            (&absent, "an absent socket dir"),
            (&file_dir, "a trapped socket dir"),
            (&no_tmux, "a PATH without tmux"),
        ] {
            assert!(
                matches!(lookup, PaneLookup::EnumerationFailed(reason) if !reason.is_empty()),
                "{what} must fail closed as EnumerationFailed, not read as no pane match"
            );
        }
    }

    /// SPEC-02 §4 as one table: the sentinel and the ghost claim are
    /// restricted to nothing, the orchestrator and the warned no-tty
    /// caller are unrestricted, and a resolved worker (pane or env
    /// fallback backed by a record) takes its record's policy. This is
    /// the resolution both the CLI gate and the MCP server share.
    #[test]
    fn policy_for_caller_keeps_the_sentinel_empty_and_the_orchestrator_unrestricted() {
        let root = std::env::temp_dir().join(format!("mx-ident-policy-{}", random_id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join(".mx/workers")).unwrap();
        std::fs::write(
            root.join(".mx/workers/child.json"),
            r#"{"name":"child","harness":"omp","task":"x","dir":"/tmp","session":"mx-child","created":1,"updated":1,"status":"running","orchestrator":"","parent":"","depth":0,"socket":"","mx_tools":["message_parent"]}"#,
        )
        .unwrap();

        let restricted = policy_for_caller(
            &root,
            &Caller::Worker {
                name: "child".to_string(),
                via: CallerVia::Pane,
            },
        );
        assert!(restricted.allows("message_parent"));
        assert!(!restricted.allows("list_workers"));
        assert_eq!(
            policy_for_caller(
                &root,
                &Caller::NoTty {
                    env_name: Some("child".to_string())
                },
            ),
            restricted,
            "an env fallback backed by a record is the same worker"
        );
        for caller in [
            Caller::PaneWithoutRecord {
                tty: "/dev/pts/9".to_string(),
                session: "mx-child".to_string(),
            },
            // Enumeration failure form (T1): no pane identified, still empty.
            Caller::PaneWithoutRecord {
                tty: "/dev/pts/9".to_string(),
                session: String::new(),
            },
            Caller::NoTty {
                env_name: Some("ghost".to_string()),
            },
        ] {
            let policy = policy_for_caller(&root, &caller);
            assert!(!policy.is_unrestricted(), "{caller:?} must not widen");
            assert!(!policy.allows("message_parent"), "{caller:?}");
            assert!(!policy.allows("list_workers"), "{caller:?}");
        }
        for caller in [
            Caller::Orchestrator,
            Caller::NoTty { env_name: None },
        ] {
            assert!(
                policy_for_caller(&root, &caller).is_unrestricted(),
                "{caller:?} is the orchestrator"
            );
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A restricted worker must not borrow a sibling's identity (and so its
    /// policy) by exporting the sibling's pane: `MX_TMUX_SOCKET` + `TMUX_PANE`
    /// pointing at a pane whose tty is not the caller's own must not resolve.
    ///
    /// The fake `list-panes` reports a pane tty that differs from this test's
    /// controlling tty, so the fast path finds no match and the slow path (no
    /// matching socket) yields `None`. Before the fix the fast path trusted the
    /// env pane and returned the sibling.
    #[test]
    fn a_spoofed_env_pane_does_not_borrow_a_siblings_identity() {
        // Serialise the process-global env mutation against any other test.
        use std::os::unix::fs::PermissionsExt;
        static ENV: Mutex<()> = Mutex::new(());
        let _guard = ENV.lock().unwrap();

        let root = std::env::temp_dir().join(format!("mx-ident-{}", random_id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join(".mx/workers")).unwrap();
        std::fs::write(
            root.join(".mx/workers/sibling.json"),
            r#"{"name":"sibling","harness":"omp","task":"x","dir":"/tmp","session":"mx-sibling","created":1,"updated":1,"status":"running","orchestrator":"","parent":"","depth":0,"socket":"","mx_tools":null}"#,
        )
        .unwrap();

        // A pane tty that cannot be this process's controlling tty.
        let own = controlling_tty();
        let sibling_tty = if own.as_deref() == Some("/dev/pts/424242") {
            "/dev/pts/424243"
        } else {
            "/dev/pts/424242"
        };

        let bin = root.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let fake = bin.join("tmux");
        let script = format!(
            r#"#!/bin/sh
if [ "$1" = "-L" ]; then shift 2; fi
case "$1" in
  list-panes) printf '%s %s\n' '{sibling_tty}' 'mx-sibling'; exit 0 ;;
  display-message) echo 'mx-sibling'; exit 0 ;;
  *) exit 0 ;;
esac
"#
        );
        std::fs::write(&fake, script).unwrap();
        let mut perms = std::fs::metadata(&fake).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&fake, perms).unwrap();

        let saved_path = env::var("PATH").ok();
        env::set_var(
            "PATH",
            format!(
                "{}:{}",
                bin.display(),
                saved_path.clone().unwrap_or_default()
            ),
        );
        env::set_var("MX_TMUX_SOCKET", "shared");
        env::set_var("TMUX_PANE", "%7");

        let got = caller_from_pane_or_tty(&root);

        env::remove_var("MX_TMUX_SOCKET");
        env::remove_var("TMUX_PANE");
        match saved_path {
            Some(p) => env::set_var("PATH", p),
            None => env::remove_var("PATH"),
        }
        let _ = std::fs::remove_dir_all(&root);

        assert_ne!(
            got.as_deref(),
            Some("sibling"),
            "a spoofed env pane must not resolve to the sibling: {got:?}"
        );
    }
}
