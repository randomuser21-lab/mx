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

/// The worker driving this process, resolved without trusting its environment.
///
/// A worker can unset `MX_AGENT`, `MX_WORKER`, `TMUX_PANE` and
/// `MX_TMUX_SOCKET`; an unset identity used to look like the orchestrator and
/// lift every tool gate. The tmux pane is the durable link: the harness runs on
/// a pty, and `/proc/self/stat` still names that pty after every variable is
/// gone. So the controlling tty is looked up across the tmux servers of this
/// user, then its session is matched against a record.
///
/// The environment is only a fallback for a process with no controlling tty
/// (a pipe, a non-Linux host): there the pane cannot be identified at all.
/// `None` means "the orchestrator, or a plain terminal": not a worker.
pub(crate) fn caller_identity(root: &Path) -> Option<String> {
    if let Some(name) = caller_from_pane_or_tty(root) {
        return Some(name);
    }
    if controlling_tty().is_some() {
        return None;
    }
    env_nonempty("MX_AGENT").or_else(|| env_nonempty("MX_WORKER"))
}

pub(crate) fn env_nonempty(key: &str) -> Option<String> {
    env::var(key)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

pub(crate) fn caller_from_pane_or_tty(root: &Path) -> Option<String> {
    // Fast path: `MX_TMUX_SOCKET` only picks which server to ask; the caller is
    // matched by its controlling tty, never by the `TMUX_PANE` it exports. A
    // restricted worker could otherwise read `list-panes -a`, point `TMUX_PANE`
    // at a sibling's pane and borrow that sibling's identity - and so its
    // policy. The controlling tty is the durable link a process cannot fake, so
    // a pane is trusted only when its tty is the caller's own. No match falls
    // through to the slow path below.
    if let Some(socket) = env_nonempty("MX_TMUX_SOCKET") {
        if let Some(tty) = controlling_tty() {
            for (pane_tty, session) in Tmux::new(&socket).pane_ttys().unwrap_or_default() {
                if pane_tty == tty {
                    if let Some(name) = worker_for_session(root, &session) {
                        return Some(name);
                    }
                }
            }
        }
    }
    let tty = controlling_tty()?;
    let dir = crate::util::socket_dir();
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let Some(socket) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        let Some(panes) = Tmux::new(&socket).pane_ttys() else {
            continue;
        };
        for (pane_tty, session) in panes {
            if pane_tty == tty {
                if let Some(name) = worker_for_session(root, &session) {
                    return Some(name);
                }
            }
        }
    }
    None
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
/// parent means "infer it from the environment".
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
    tmux: &dyn crate::backend::Backend,
    known: &[Worker],
) -> String {
    if !cfg.general.orchestrator_session.trim().is_empty() {
        return cfg.general.orchestrator_session.trim().to_string();
    }
    orchestrator_from_env_or_tmux(cfg, tmux, known)
}

pub(crate) fn orchestrator_session_for_tui(tmux: &dyn crate::backend::Backend, root: &Path) -> String {
    let cfg = Config::load(root).unwrap_or_default();
    let listed = crate::registry::list(root).unwrap_or_default();
    orchestrator_session_among(&cfg, tmux, &listed)
}

/// The fallbacks both a spawn and the dashboard share.
pub(crate) fn orchestrator_from_env_or_tmux(
    cfg: &Config,
    tmux: &dyn crate::backend::Backend,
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
    tmux: &dyn crate::backend::Backend,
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
