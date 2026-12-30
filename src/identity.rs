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
    // `/` is allowed so a role name can read like a branch name, which means a
    // path segment can be `..`: `--name ../../../tmp/x` used to write (and let
    // `kill` delete) an arbitrary file through the approval sidecar. The
    // sidecar also refuses to build such a path on its own
    // (`approval_file`), so this is the first of two layers, not the only one.
    if name.starts_with('/') || name.split(['/', '\\']).any(|segment| segment == "..") {
        return Err("worker name must not be absolute or contain a `..` segment".to_string());
    }
    Ok(())
}

/// The next step after a name no record has.
pub(crate) const LIST_HINT: &str = "`mx worker list` shows the workers that exist";

/// The error every surface gives for a worker name with no record. One
/// helper keeps `restart`, `kill` and `send_as` from drifting apart.
pub(crate) fn unknown_worker_error(name: &str) -> String {
    format!(
        "worker `{}` does not exist; {LIST_HINT}",
        display_safe(name, false)
    )
}

/// The error `wait` gives for requested names that never resolved.
pub(crate) fn unknown_wait_error(unknown: &[String]) -> String {
    format!(
        "unknown worker `{}`; {LIST_HINT}",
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
    /// Controlling tty present, and it is no worker's pane: a plain human
    /// terminal, the user's own tmux session, the dashboard. The environment
    /// is ignored even if it names a worker.
    Orchestrator,
    /// A worker, but none of this project's: the controlling tty is a pane
    /// that shows it belongs to mx (see `is_worker_pane`) and no record here
    /// carries its session (record deleted, registry unreadable, `--root` on
    /// another project). It has no name here, so it is restricted to nothing
    /// and never the orchestrator (ID-03).
    ///
    /// `tty` is empty when there is no controlling tty and the environment
    /// names a worker of another project; `session` is then that name.
    ///
    /// Also the fail-closed form when tmux enumeration itself fails (socket
    /// dir unreadable, `tmux` missing or failing): no pane could be identified
    /// at all, so `session` is empty. A failed enumeration is never
    /// `Orchestrator` - that would turn "could not look" into `all()` for a
    /// worker pane that hid its server. When the environment names a worker of
    /// this project, it is `NoTty` with that claim instead. A socket dir that does not exist is
    /// not a failure: no tmux server has run since the last reboot.
    PaneWithoutRecord { tty: String, session: String },
    /// No controlling tty, or a tmux that could not be asked about it while the
    /// environment names a worker. `env_name` is a *claimed* name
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
    /// it is made (spawn-parent resolution).
    pub(crate) fn resolved_worker(&self, root: &Path) -> Option<Caller> {
        match self {
            Caller::Worker { .. } => Some(self.clone()),
            Caller::NoTty {
                env_name: Some(name),
            } => match crate::registry::find(root, name) {
                Ok(Some(_)) => Some(Caller::Worker {
                    name: name.clone(),
                    via: CallerVia::EnvFallback,
                }),
                _ => None,
            },
            Caller::Orchestrator
            | Caller::PaneWithoutRecord { .. }
            | Caller::NoTty { env_name: None } => None,
        }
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
                "cannot spawn: this process's tmux pane could not be identified (tmux enumeration failed, tty `{}`); it cannot spawn a worker",
                display_safe(tty, false)
            )),
            Caller::PaneWithoutRecord { tty, session } if tty.is_empty() => Err(format!(
                "cannot spawn: this process belongs to worker `{}` of another project; it cannot spawn a worker here",
                display_safe(session, false)
            )),
            Caller::PaneWithoutRecord { tty, session } => Err(format!(
                "cannot spawn: this process runs on tmux pane `{}` (tty `{}`) but no worker record exists for that session; it cannot spawn a worker",
                display_safe(session, false),
                display_safe(tty, false)
            )),
            Caller::NoTty { env_name: Some(name) } => Err(format!(
                "cannot spawn: worker `{}` named by the environment has no worker record; it cannot spawn a worker",
                display_safe(name, false)
            )),
        }
    }
}

/// Resolve the caller of this process (SPEC-02 §3). The first pane whose
/// tty matches the controlling tty decides: a record for its session makes
/// a pane worker, a worker pane with no record makes
/// [`Caller::PaneWithoutRecord`] and stops (never a fall-through to the
/// environment or to the orchestrator), and the user's own pane, or no pane
/// match at all *after a completed enumeration*, makes the orchestrator. A
/// failed enumeration - socket dir unreadable, `tmux` missing or failing -
/// makes the restricted `PaneWithoutRecord { session: "" }` instead: "could
/// not look" must not read as "looked, and no pane is mine". The environment is
/// consulted, and only as a claim, by a process with no controlling tty and
/// after a failed enumeration, which cannot say more about the caller either.
pub(crate) fn resolve_caller(root: &Path) -> Caller {
    resolve_caller_on(root, &caller_ttys())
}

/// [`resolve_caller`] for a process on `ttys` (see [`caller_ttys`]).
fn resolve_caller_on(root: &Path, ttys: &[String]) -> Caller {
    if let Some(tty) = ttys.first() {
        let tty = tty.clone();
        return match caller_from_pane_ttys(root, ttys) {
            PaneLookup::Worker(name) => Caller::Worker {
                name,
                via: CallerVia::Pane,
            },
            PaneLookup::WithoutRecord(session) => Caller::PaneWithoutRecord { tty, session },
            PaneLookup::EnumerationFailed(reason) => {
                warn_enumeration_failed_once(&reason);
                // The sandbox of Codex hides every tmux server from its
                // worker. The environment may then name a worker, as it does
                // for a process without a terminal, and never the orchestrator.
                match env_worker_name().filter(|_| crate::util::env_describes_project(root)) {
                    Some(name) => Caller::NoTty {
                        env_name: Some(name),
                    },
                    None => Caller::PaneWithoutRecord {
                        tty,
                        session: String::new(),
                    },
                }
            }
            PaneLookup::NoMatch => Caller::Orchestrator,
        };
    }
    match env_worker_name() {
        // The name is a worker of the project in `MX_PROJECT`. A record of the
        // same name in `root` is another worker.
        Some(session) if !crate::util::env_describes_project(root) => Caller::PaneWithoutRecord {
            tty: String::new(),
            session,
        },
        env_name => Caller::NoTty { env_name },
    }
}

fn env_worker_name() -> Option<String> {
    env_nonempty("MX_AGENT").or_else(|| env_nonempty("MX_WORKER"))
}

/// Legacy claimed-name view of [`resolve_caller`], kept for consumers not
/// yet migrated to `Caller` (the self-kill guard, message append).
///
/// `None` is the user (or an orchestrator mx did not start), and an
/// unidentified pane whose environment names nobody. Every worker is `Some`:
/// its name when it is this project's, otherwise a label that no record can
/// carry (`check_name` refuses the parentheses), so a worker of another
/// project never passes for the user or for its namesake here.
pub(crate) fn caller_identity(root: &Path) -> Option<String> {
    identity_of(resolve_caller(root), root)
}

fn identity_of(caller: Caller, root: &Path) -> Option<String> {
    match caller {
        Caller::Worker { name, .. } => Some(name),
        Caller::NoTty { env_name } => env_name,
        Caller::Orchestrator => None,
        Caller::PaneWithoutRecord { session, .. } if session.is_empty() => {
            env_nonempty("MX_WORKER").filter(|_| crate::util::env_describes_project(root))
        }
        Caller::PaneWithoutRecord { session, .. } => {
            Some(format!("{session} (no record in this project)"))
        }
    }
}

pub(crate) fn env_nonempty(key: &str) -> Option<String> {
    env::var(key)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// Total pane resolution for the caller's ttys: the first pane (on the
/// `MX_TMUX_SOCKET` server first, then on every server in the socket dir)
/// whose tty matches decides, record or no record. `NoMatch` is a pane that
/// is not a worker's, or a completed enumeration with no matching pane; any
/// enumeration failure is `EnumerationFailed` (first reason kept), never
/// silently dropped.
enum PaneLookup {
    Worker(String),
    WithoutRecord(String),
    EnumerationFailed(String),
    NoMatch,
}

/// Warn once per process that caller identity could not be resolved by
/// enumeration. `resolve_caller` runs several times per command (lineage
/// gate, then the command itself), so an unwarned failure would repeat.
fn warn_enumeration_failed_once(reason: &str) {
    static WARNED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    if WARNED.set(()).is_ok() {
        crate::log::warning(
            "identity",
            &format!(
                "cannot enumerate tmux panes to identify the caller ({}); it cannot spawn a worker and is never the orchestrator",
                display_safe(reason, false)
            ),
        );
    }
}

/// Whether a pane no record of this project carries is a worker's: it sits on
/// a server mx created, its session has the project's worker prefix, or
/// `MX_WORKER` is set in its session or in this process. Without such
/// evidence it is the user's own tmux, which is where an orchestrator runs. The
/// configured `orchestrator_session` is theirs wherever it is and whatever its
/// name, as long as no `MX_WORKER` says otherwise.
fn is_worker_pane(root: &Path, server: &Tmux, session: &str) -> bool {
    if env_nonempty("MX_WORKER").is_some() || server.session_env_has(session, "MX_WORKER") {
        return true;
    }
    let general = Config::load(root).unwrap_or_default().general;
    if general.orchestrator_session.trim() == session {
        return false;
    }
    let prefix = general.session_prefix;
    crate::config::is_project_socket(&server.socket)
        || (!prefix.is_empty() && session.starts_with(&prefix))
}

fn caller_from_pane_ttys(root: &Path, ttys: &[String]) -> PaneLookup {
    // Fast path: `MX_TMUX_SOCKET` only picks which server to ask; the caller is
    // matched by its controlling tty, never by the `TMUX_PANE` it exports. A
    // worker could otherwise read `list-panes -a`, point `TMUX_PANE` at a
    // sibling's pane and borrow that sibling's identity. The controlling tty is
    // the durable link a process cannot fake, so
    // a pane is trusted only when its tty is the caller's own. No match falls
    // through to the slow path below, but a match is final, with a record or
    // without: a tty belongs to one pane.
    //
    // Enumeration failures are accumulated, not swallowed: an unreadable
    // socket dir, a `PATH` without `tmux`, or a wedged server all used to read
    // as "no match" and resolve to the orchestrator (`all()`). Only a match
    // short-circuits - it is positive
    // proof of the caller's pane - every other outcome keeps the first
    // failure reason and fails closed.
    let mut failure: Option<String> = None;
    let mut note_failure = |reason: String| {
        if failure.is_none() {
            failure = Some(reason);
        }
    };
    let scan = |server: &Tmux, panes: &[(String, String)]| {
        ttys.iter()
            .find_map(|tty| panes.iter().find(|(pane_tty, _)| pane_tty == tty))
            .map(
                |(_, session)| match worker_for_session(root, &server.socket, session) {
                    Some(name) => PaneLookup::Worker(name),
                    None if is_worker_pane(root, server, session) => {
                        PaneLookup::WithoutRecord(session.clone())
                    }
                    None => PaneLookup::NoMatch,
                },
            )
    };
    if let Some(socket) = env_nonempty("MX_TMUX_SOCKET") {
        let server = Tmux::new(&socket);
        match server.pane_ttys_state() {
            Ok(panes) => {
                if let Some(found) = scan(&server, &panes) {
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
        // tmux creates it with its first server, and a reboot empties /tmp.
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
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
                let server = Tmux::new(&socket);
                match server.pane_ttys_state() {
                    Ok(panes) => {
                        if let Some(found) = scan(&server, &panes) {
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

/// The worker on `session` of the server `socket`. Every project has its own
/// server, so the session name alone also matches another project's worker.
fn worker_for_session(root: &Path, socket: &str, session: &str) -> Option<String> {
    crate::registry::list(root)
        .ok()?
        .into_iter()
        .find(|w| *w.session == *session && socket_ref(w) == socket)
        .map(|w| w.name.to_string())
}

/// The ptys this process runs on, nearest first: its controlling terminal,
/// then those of its ancestors. Empty without a controlling terminal.
///
/// The ancestors matter to a harness that runs its commands on a pty of its
/// own: that pty is no tmux pane, but the harness above it is on one. The walk
/// cannot leave the pane, because a tmux server is a daemon child of init.
fn caller_ttys() -> Vec<String> {
    let mut ttys: Vec<String> = Vec::new();
    let mut pid = "self".to_string();
    // A bound against a `/proc` that changes under the walk.
    for _ in 0..64 {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
        let Some((parent, tty)) = parse_stat(&stat) else {
            break;
        };
        match tty {
            Some(tty) if !ttys.contains(&tty) => ttys.push(tty),
            None if ttys.is_empty() => break,
            _ => {}
        }
        if parent <= 1 {
            break;
        }
        pid = parent.to_string();
    }
    ttys
}

/// The parent pid and the controlling pty in one `/proc/<pid>/stat` line.
///
/// Field 7 is the controlling terminal's device number in Linux `dev_t`
/// encoding. Only a Unix98 pty (`/dev/pts/N`, major 136) can be a tmux pane;
/// a process with no controlling terminal reports 0.
fn parse_stat(stat: &str) -> Option<(u32, Option<String>)> {
    // The comm field is parenthesised and may contain spaces or `)`, so the
    // fields after it start only at the last `) `.
    let mut fields = stat.rsplit_once(") ")?.1.split_whitespace();
    let parent = fields.nth(1)?.parse().ok()?;
    let tty_nr: u32 = fields.nth(2)?.parse().ok()?;
    let major = (tty_nr >> 8) & 0xfff;
    let minor = (tty_nr & 0xff) | ((tty_nr >> 12) & 0xfff00);
    Some((parent, (major == 136).then(|| format!("/dev/pts/{minor}"))))
}

/// Work out the parent of a worker that did not name one explicitly.
///
/// `Some("")` is an explicit root: restore and restart pass the saved parent
/// verbatim, and falling back to the environment there turned a root record
/// into a child of the restoring worker, creating a cycle. Only an absent
/// parent means "infer it from the environment". That inference is legacy
/// plumbing for the internal restart/restore paths: the spawn surfaces (CLI
/// single and team) pass `Some(caller.spawn_parent(..))` instead, so the
/// environment alone no longer decides a new worker's parent (ID-01/02).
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
pub(crate) fn orchestrator_session_among(cfg: &Config, tmux: &Tmux, known: &[Worker]) -> String {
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
pub(crate) fn orchestrator_from_env_or_tmux(cfg: &Config, tmux: &Tmux, known: &[Worker]) -> String {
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

pub(crate) fn unmanaged_session(cfg: &Config, tmux: &Tmux, known: &[Worker]) -> String {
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
    use crate::identity::*;
    use std::sync::{Mutex, MutexGuard, OnceLock};

    /// One lock for every test that mutates the process environment.
    ///
    /// These tests used four separate `static ENV: Mutex<()>` declarations —
    /// which is four separate locks, i.e. no mutual exclusion between the tests
    /// that need it. Harmless under nextest (a process per test) and live under
    /// `cargo test`, where the same binary runs them in threads: one test sets
    /// `PATH` while another reads it. A poisoned mutex is still a held one, so
    /// the guard is taken through this helper rather than unwrapped at each
    /// call site.
    fn env_guard() -> MutexGuard<'static, ()> {
        static ENV: OnceLock<Mutex<()>> = OnceLock::new();
        ENV.get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// CF-04: a config that breaks mid-session must neither silently
    /// reset the configured orchestrator session to the default nor
    /// lose the last valid config the dashboard was using.
    #[test]
    fn tui_config_lookup_keeps_the_last_valid_config_on_a_broken_load() {
        let _guard = env_guard();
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

    /// `check_name` allows `/` so a role name can read like a branch name, and
    /// that made `..` a path segment. The approval sidecar joins the raw name,
    /// so `--name ../../../tmp/x --approve` wrote a file outside the project
    /// state directory, and `kill`/`deny` deleted it. Validation refuses the
    /// traversal; `approval_file` folds the separators as the second layer.
    #[test]
    fn a_worker_name_cannot_address_a_path_outside_its_store() {
        assert!(check_name("good-name").is_ok());
        assert!(
            check_name("fix/cli").is_ok(),
            "a role name may read like a branch"
        );
        assert!(
            check_name("a..b").is_ok(),
            "only a whole `..` segment escapes"
        );
        for bad in ["../escape", "a/../../escape", "..", "/abs/path"] {
            assert!(
                check_name(bad).is_err(),
                "`{bad}` must not be a worker name"
            );
        }
        // The sidecar is the file that gets written and deleted, so it must
        // stay under `approvals/` even for a name validation would pass.
        let root = Path::new("/tmp/mx-approval-root");
        for name in ["../escape", "a/b", "/abs", "plain"] {
            let path = crate::worker::approval_file(root, name);
            let approvals = crate::util::project_state_dir(root).join("approvals");
            assert!(
                path.parent() == Some(approvals.as_path()),
                "{name} escaped to {}",
                path.display()
            );
        }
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

    /// A project root and a fake `tmux` whose servers are files: `serve` sets
    /// the `list-panes` answer of one socket, any other server is not running.
    /// `HOME` and the state home are private, and the environment is restored
    /// on drop.
    struct Servers {
        root: crate::util::TempRoot,
        saved: Vec<(&'static str, Option<std::ffi::OsString>)>,
        _guard: MutexGuard<'static, ()>,
    }

    const TTY: &str = "/dev/pts/424242";

    impl Servers {
        fn new(tag: &str) -> Self {
            use std::os::unix::fs::PermissionsExt as _;
            let guard = env_guard();
            let root = crate::util::TempRoot::new(tag);
            let dir: &Path = root.as_ref();
            let bin = dir.join("bin");
            std::fs::create_dir_all(&bin).unwrap();
            std::fs::create_dir_all(dir.join("home")).unwrap();
            let fake = bin.join("tmux");
            std::fs::write(
                &fake,
                format!(
                    "#!/bin/sh\nsocket=$2; shift 3\ncase \"$1\" in\n  list-panes) cat '{0}'/panes-\"$socket\" 2>/dev/null && exit 0\n    echo 'no server running on x' >&2; exit 1 ;;\n  show-environment) cat '{0}'/env-\"$socket\" 2>/dev/null ;;\nesac\n",
                    dir.display()
                ),
            )
            .unwrap();
            std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
            let path = format!("{}:{}", bin.display(), env::var("PATH").unwrap_or_default());
            let mut servers = Servers {
                root,
                saved: Vec::new(),
                _guard: guard,
            };
            let base = servers.dir().to_path_buf();
            servers.set("PATH", Some(path.as_ref()));
            servers.set("TMUX_TMPDIR", Some(base.as_os_str()));
            servers.set("HOME", Some(base.join("home").as_os_str()));
            servers.set("XDG_CONFIG_HOME", None);
            servers.set("MX_STATE_HOME", Some(base.join("state").as_os_str()));
            for key in ["MX_AGENT", "MX_WORKER", "MX_PROJECT", "MX_TMUX_SOCKET"] {
                servers.set(key, None);
            }
            servers
        }

        fn dir(&self) -> &Path {
            self.root.as_ref()
        }

        fn set(&mut self, key: &'static str, value: Option<&std::ffi::OsStr>) {
            self.saved.push((key, env::var_os(key)));
            match value {
                Some(value) => env::set_var(key, value),
                None => env::remove_var(key),
            }
        }

        fn serve(&self, socket: &str, panes: &str) {
            let dir = crate::util::socket_dir();
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join(socket), "").unwrap();
            std::fs::write(self.dir().join(format!("panes-{socket}")), panes).unwrap();
        }

        fn caller(&self, tty: &str) -> Caller {
            resolve_caller_on(self.dir(), &[tty.to_string()])
        }
    }

    impl Drop for Servers {
        fn drop(&mut self) {
            for (key, value) in self.saved.drain(..).rev() {
                match value {
                    Some(value) => env::set_var(key, value),
                    None => env::remove_var(key),
                }
            }
        }
    }

    /// Save a worker of the project `root`, on its default session.
    fn record(root: &Path, name: &str, socket: &str) {
        let worker = crate::worker::build_record(
            &crate::worker::SpawnRequest::default(),
            name,
            "claude",
            "x",
            root,
            &format!("mx-{name}"),
            "",
            "",
            0,
            socket,
            "",
            1,
        );
        crate::registry::save(root, &worker).unwrap();
    }

    fn pane_worker(name: &str) -> Caller {
        Caller::Worker {
            name: name.to_string(),
            via: CallerVia::Pane,
        }
    }

    /// The slow path (no `MX_TMUX_SOCKET`) walks every socket in the user's
    /// socket dir and matches the caller by its controlling tty. This is the
    /// durable link a restricted worker cannot forge.
    #[test]
    fn the_slow_path_matches_the_callers_tty_across_socket_dirs() {
        let servers = Servers::new("ident-slow");
        servers.serve("default", "/dev/pts/1 work\n");
        servers.serve("mx-p-0123abcd", &format!("{TTY} mx-lead\n"));
        record(servers.dir(), "lead", "mx-p-0123abcd");
        assert_eq!(servers.caller(TTY), pane_worker("lead"));

        // Same pane, record deleted: the total resolution is the sentinel,
        // not `None`/orchestrator and not a fall-through to the environment
        // (ID-03).
        crate::registry::remove(servers.dir(), "lead").unwrap();
        let without = servers.caller(TTY);
        assert!(
            matches!(&without, Caller::PaneWithoutRecord { session, .. } if session == "mx-lead"),
            "a matched pane with no record must resolve to PaneWithoutRecord: {without:?}"
        );
        assert_eq!(
            without.claimed_name(),
            None,
            "the sentinel claims no invocable name"
        );
    }

    /// P0-05: the user's own tmux session is where mx is run from. A pane with
    /// no record is a worker's only when something says so.
    #[test]
    fn the_users_own_pane_is_not_an_orphan_worker() {
        let mut servers = Servers::new("ident-own");
        servers.serve("default", &format!("{TTY} main\n"));
        assert_eq!(servers.caller(TTY), Caller::Orchestrator);
        assert_eq!(identity_of(servers.caller(TTY), servers.dir()), None);

        let orphan = |servers: &Servers, tty: &str, why: &str| {
            let caller = servers.caller(tty);
            assert!(
                matches!(&caller, Caller::PaneWithoutRecord { .. }),
                "{why}: {caller:?}"
            );
            assert!(caller.spawn_parent(servers.dir()).is_err(), "{why}");
        };
        servers.serve("default", &format!("{TTY} mx-gone\n"));
        orphan(&servers, TTY, "the worker prefix");
        let config = crate::util::project_config_path(servers.dir());
        std::fs::create_dir_all(config.parent().unwrap()).unwrap();
        std::fs::write(&config, "[general]\norchestrator_session = \"mx-gone\"\n").unwrap();
        assert_eq!(servers.caller(TTY), Caller::Orchestrator);
        std::fs::write(servers.dir().join("env-default"), "MX_WORKER=gone\n").unwrap();
        orphan(&servers, TTY, "MX_WORKER in the configured session");
        std::fs::remove_file(servers.dir().join("env-default")).unwrap();
        std::fs::remove_file(&config).unwrap();
        servers.serve("default", &format!("{TTY} main\n"));
        std::fs::write(servers.dir().join("env-default"), "MX_WORKER=gone\n").unwrap();
        orphan(&servers, TTY, "MX_WORKER in the session");
        std::fs::remove_file(servers.dir().join("env-default")).unwrap();
        servers.set("MX_WORKER", Some("gone".as_ref()));
        orphan(&servers, TTY, "MX_WORKER in the process");
        servers.set("MX_WORKER", None);
        servers.serve("mx-p-0123abcd", "/dev/pts/7 main\n");
        orphan(&servers, "/dev/pts/7", "a project server");
    }

    /// P1-26: every project has a `mx-tests` session on its own server, and a
    /// `--root` on another project must not turn a worker into its namesake.
    #[test]
    fn a_worker_is_not_its_namesake_in_another_project() {
        let mut servers = Servers::new("ident-namesake");
        let other = servers.dir().join("other");
        std::fs::create_dir_all(&other).unwrap();
        servers.serve("mx-a-0123abcd", &format!("{TTY} mx-tests\n"));
        record(servers.dir(), "tests", "mx-a-0123abcd");
        record(&other, "tests", "mx-b-0123abcd");
        let tty = [TTY.to_string()];
        assert_eq!(servers.caller(TTY), pane_worker("tests"));
        let foreign = resolve_caller_on(&other, &tty);
        assert!(
            matches!(&foreign, Caller::PaneWithoutRecord { .. }),
            "{foreign:?}"
        );
        let label = identity_of(foreign, &other).expect("a worker is never the user");
        assert!(check_name(&label).is_err(), "{label} could be a record");

        // The same without a terminal, where only the environment speaks.
        let own = servers.dir().to_path_buf();
        servers.set("MX_AGENT", Some("tests".as_ref()));
        servers.set("MX_PROJECT", Some(own.as_os_str()));
        servers.set("MX_TMUX_SOCKET", Some("mx-a-0123abcd".as_ref()));
        assert_eq!(
            resolve_caller_on(&own, &[]).effective_worker_name(&own),
            Some("tests".to_string())
        );
        let foreign = resolve_caller_on(&other, &[]);
        assert_eq!(foreign.effective_worker_name(&other), None);
        assert!(foreign.spawn_parent(&other).is_err());

        // And the server mx talks to is the one of the project it was given.
        let cfg = Config::default();
        assert_eq!(crate::config::socket_for(&cfg, &own, None), "mx-a-0123abcd");
        assert_ne!(
            crate::config::socket_for(&cfg, &other, None),
            "mx-a-0123abcd"
        );
    }

    /// A harness that runs commands on its own pty is still on its pane.
    #[test]
    fn a_nested_pty_resolves_through_its_ancestors() {
        let servers = Servers::new("ident-nested");
        servers.serve("mx-p-0123abcd", &format!("{TTY} mx-lead\n"));
        record(servers.dir(), "lead", "mx-p-0123abcd");
        let ttys = ["/dev/pts/9".to_string(), TTY.to_string()];
        assert_eq!(resolve_caller_on(servers.dir(), &ttys), pane_worker("lead"));
        assert_eq!(
            parse_stat("12 (a) b) S 34 12 12 34821 12 0 0"),
            Some((34, Some("/dev/pts/5".to_string())))
        );
        assert_eq!(parse_stat("12 (sh) S 1 12 12 0 -1 0"), Some((1, None)));
    }

    /// T1 fail-open regression: a failed tmux enumeration is not "no pane
    /// matches", which becomes `Caller::Orchestrator`. A socket dir that does
    /// not exist is not a failure: tmux creates it with its first server, so
    /// mx used to refuse every spawn after a reboot (P0-05).
    #[test]
    fn enumeration_failure_is_not_a_no_match_pane_lookup() {
        let mut servers = Servers::new("ident-enum");
        let ttys = [TTY.to_string()];
        assert!(
            !crate::util::socket_dir().exists(),
            "the fixture must start without a socket dir"
        );
        assert!(
            matches!(
                caller_from_pane_ttys(servers.dir(), &ttys),
                PaneLookup::NoMatch
            ),
            "an absent socket dir means no tmux server"
        );

        // The socket dir path cannot be a directory.
        let file = servers.dir().join("tmpdir-file");
        std::fs::write(&file, "x").unwrap();
        servers.set("TMUX_TMPDIR", Some(file.as_os_str()));
        let unreadable = caller_from_pane_ttys(servers.dir(), &ttys);

        // A socket to probe and no `tmux` to probe it with.
        let base = servers.dir().to_path_buf();
        servers.set("TMUX_TMPDIR", Some(base.as_os_str()));
        servers.serve("default", "");
        servers.set("PATH", Some(base.join("empty-bin").as_os_str()));
        let no_tmux = caller_from_pane_ttys(servers.dir(), &ttys);

        for (lookup, what) in [
            (&unreadable, "an unreadable socket dir"),
            (&no_tmux, "a PATH without tmux"),
        ] {
            assert!(
                matches!(lookup, PaneLookup::EnumerationFailed(reason) if !reason.is_empty()),
                "{what} must fail closed as EnumerationFailed, not read as no pane match"
            );
        }

        // P0-03: Codex's sandbox hides tmux from its worker. What the
        // environment says is then a claim, for this project only.
        let caller = resolve_caller_on(&base, &ttys);
        assert!(
            matches!(&caller, Caller::PaneWithoutRecord { session, .. } if session.is_empty()),
            "{caller:?}"
        );
        servers.set("MX_AGENT", Some("w".as_ref()));
        servers.set("MX_PROJECT", Some(base.as_os_str()));
        let env_name = Some("w".to_string());
        assert_eq!(resolve_caller_on(&base, &ttys), Caller::NoTty { env_name });
        servers.set("MX_PROJECT", Some(base.join("other").as_os_str()));
        let caller = resolve_caller_on(&base, &ttys);
        assert!(
            matches!(&caller, Caller::PaneWithoutRecord { .. }),
            "{caller:?}"
        );
    }

    /// A worker must not borrow a sibling's identity by exporting the
    /// sibling's pane: `MX_TMUX_SOCKET` + `TMUX_PANE` pointing at a pane whose
    /// tty is not the caller's own must not resolve.
    #[test]
    fn a_spoofed_env_pane_does_not_borrow_a_siblings_identity() {
        let mut servers = Servers::new("ident-spoof");
        servers.serve("shared", "/dev/pts/7 mx-sibling\n");
        record(servers.dir(), "sibling", "shared");
        servers.set("MX_TMUX_SOCKET", Some("shared".as_ref()));
        servers.set("TMUX_PANE", Some("%7".as_ref()));
        // The record is found from its own tty, so the refusal below is about
        // the tty and not about a fixture nothing reads.
        assert_eq!(servers.caller("/dev/pts/7"), pane_worker("sibling"));
        assert_eq!(servers.caller(TTY), Caller::Orchestrator);
    }
}
