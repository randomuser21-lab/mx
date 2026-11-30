//! Bubblewrap profiles for workers.
//!
//! A profile names the paths a worker may read and write, plus how it reaches
//! the network. `mx` adds the mounts a worker genuinely needs (its cwd, the
//! read-only project state directory and the tmux socket), so a sandboxed
//! worker can still use the dashboard, its MCP wiring and nested mx calls
//! without being able to rewrite its record or its tool policy.
use crate::config::{expand, Config, Vars};
use crate::util::{display_safe, shell_quote, which};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};

#[derive(Debug)]
pub struct Resolved {
    pub name: String,
    pub args: Vec<String>,
    /// `Some` when the sandbox joins a prepared network namespace through
    /// `ip netns exec`; `args` are then the wrapper's arguments only.
    pub netns: Option<String>,
    /// Shell snippet the caller must prepend to the harness command: it starts
    /// one `mx sandbox bridge-in` per loopback port before the harness runs.
    /// Empty when nothing is bridged, so a profile without `loopback` produces
    /// exactly the command it produced before bridges existed.
    pub prefix: String,
    /// The worker's cgroup v2 directory when the profile sets `memory_mb` and a
    /// writable cgroup v2 hierarchy exists; the caller moves the worker's pid
    /// into it once the session runs. `None` means no limit is enforced.
    pub cgroup: Option<PathBuf>,
}

/// Build the wrapper prefix for a worker, or `None` when no sandbox applies.
///
/// The returned arguments must be followed by `--` and the harness command.
pub fn wrap(
    root: &Path,
    cfg: &Config,
    profile_name: &str,
    vars: &Vars,
    socket_file: Option<&Path>,
) -> Result<Option<Resolved>, String> {
    let profile_name = profile_name.trim();
    if profile_name.is_empty() || profile_name == "none" {
        return Ok(None);
    }
    let profile = cfg.sandbox(profile_name).ok_or_else(|| {
        format!(
            "unknown sandbox `{}` (available: {})",
            display_safe(profile_name, false),
            if cfg.sandboxes.is_empty() {
                "none configured; add [sandboxes.NAME] to .mx/config.toml".to_string()
            } else {
                cfg.sandboxes
                    .iter()
                    .map(|s| display_safe(&s.name, false))
                    .collect::<Vec<_>>()
                    .join(", ")
            }
        )
    })?;
    if which(&profile.command).is_none() {
        return Err(format!(
            "sandbox `{}` needs `{}`, which is not on PATH",
            display_safe(&profile.name, false),
            display_safe(&profile.command, false)
        ));
    }
    if profile.read_only.is_empty() {
        return Err(format!(
            "sandbox `{}` has an empty read_only list; at least one path (usually \"/\") is required",
            display_safe(&profile.name, false)
        ));
    }
    let mut args = vec![
        "--die-with-parent".to_string(),
        "--unshare-pid".to_string(),
        "--unshare-ipc".to_string(),
        "--unshare-uts".to_string(),
    ];
    // `network = "filtered"` with an empty allowlist has nothing to allow,
    // so it behaves exactly like `network = false`.
    let filtered = profile.network.is_filtered() && !profile.allow_domains.is_empty();
    if profile.network.is_isolated() || (profile.network.is_filtered() && !filtered) {
        // `--unshare-net` is rejected outright on hosts that forbid it (for
        // example a container without CAP_SYS_ADMIN). Starting the harness
        // anyway would quietly run it unsandboxed, so fail here instead.
        if !network_isolation_available(&profile.command) {
            return Err(format!(
                "sandbox `{}` asks for network isolation, but `{}` cannot create a network namespace on this host (try network = true)",
                display_safe(&profile.name, false),
                display_safe(&profile.command, false)
            ));
        }
        args.push("--unshare-net".to_string());
    }
    if profile.unshare_user {
        // Without this, a sandboxed process can create a user namespace of
        // its own, where the capabilities it gains apply to the namespaces
        // around it, and escape through them. --disable-userns refuses
        // nested user namespaces and is only accepted together with
        // --unshare-user.
        args.push("--unshare-user".to_string());
        args.push("--disable-userns".to_string());
    }
    if profile.unshare_cgroup {
        // Best effort: a host without cgroup namespaces is not a reason to
        // refuse to start the worker.
        args.push("--unshare-cgroup-try".to_string());
    }
    // `bwrap` applies its mounts in argument order, and `--ro-bind / /`
    // recurses into every directory. Everything that narrows the recursive
    // bind therefore has to come after it: the fresh /dev and /proc (mounted
    // first, they were replaced by the host's, so the sandbox saw a /dev
    // where even `/dev/null` answered EACCES and a /proc that still showed
    // every host pid despite `--unshare-pid`), the socket masks and the
    // write protection below.
    let mut writable: Vec<PathBuf> = Vec::new();
    for path in profile.read_only.iter() {
        let path = expand_path(path, vars)?;
        push_bind(&mut args, &path, true);
    }
    for path in profile.writable.iter() {
        let path = expand_path(path, vars)?;
        push_unique(&mut writable, path);
    }
    // A worker must always be able to write where it works, where mx keeps
    // its state, and where the tmux server listens. Without these the harness
    // starts and then fails on its first write.
    push_unique(
        &mut writable,
        PathBuf::from(vars.dir)
            .canonicalize()
            .unwrap_or_else(|_| PathBuf::from(vars.dir)),
    );
    // The socket file is bound below, not its directory: binding
    // /tmp/tmux-<uid> rw gave the sandbox every tmux server on the machine,
    // including the orchestrator's, which is a host escape.
    for path in &writable {
        if !path.exists() {
            crate::util::ensure_dir(path).map_err(|e| {
                format!(
                    "sandbox `{}` needs a writable directory but {} cannot be created: {}",
                    display_safe(&profile.name, false),
                    display_safe(&path.display().to_string(), false),
                    display_safe(&e.to_string(), false)
                )
            })?;
        }
        push_bind(&mut args, &path, false);
    }
    if let Some(socket) = socket_file {
        // The harness and its MCP children must reach this project's server.
        // The file exists by the time bwrap runs: the tmux server creates it
        // before executing the session command that contains this wrapper.
        //
        // The socket is a command channel: connecting and writing a command
        // is how a client drives panes, so a read-write bind would hand the
        // worker the host's shell through the orchestrator's panes. It is
        // bound read-only instead, which changes nothing for a client:
        // connect(2) and write(2) on a unix socket go through the inode
        // permissions, not the mount flags.
        push_bind(&mut args, &socket, true);
        // Other servers' sockets stay visible through the read-only root but
        // are replaced by /dev/null, so a worker cannot steer a foreign pane
        // or the orchestrator's shell.
        if let Some(dir) = socket.parent() {
            if let Ok(entries) = std::fs::read_dir(dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path != socket {
                        push_mask(&mut args, &path);
                    }
                }
            }
        }
    }
    // `.mx` is read-only even when a writable directory above it
    // (the worker's own cwd) would otherwise expose it. A worker that could
    // rewrite its record could clear `mx_tools` and leave its policy.
    let state = crate::util::project_state_dir(root);
    crate::util::ensure_dir(&state).map_err(|e| {
        format!(
            "sandbox `{}` needs {} but it cannot be created: {}",
            display_safe(&profile.name, false),
            display_safe(&state.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })?;
    push_self_bind(&mut args, &state);
    // The state directory itself stays read-only, but each harness that
    // persists state under it needs its own directory writable. These binds
    // must come *after* the read-only state bind: bwrap applies mounts in
    // order, and a writable bind of a child made before it was overwritten by
    // the recursive read-only bind of the parent. Without them OMP logged
    // `EROFS` on every conversation write and never started.
    for path in crate::harness::state_paths(root, vars.session) {
        crate::util::ensure_dir(&path).map_err(|e| {
            format!(
                "sandbox `{}` needs the harness state directory {} but it cannot be created: {}",
                display_safe(&profile.name, false),
                display_safe(&path.display().to_string(), false),
                display_safe(&e.to_string(), false)
            )
        })?;
        push_bind(&mut args, &path, false);
    }
    // The one exception is the caller's own status channel: a self-report
    // only, never the policy. Worker records stay unwritable. It must be a
    // regular file: binding a symlink would hand the worker its target as a
    // writable host file.
    let channel = crate::registry::status_channel(root, vars.name);
    crate::registry::prepare_status_channel(root, vars.name).map_err(|e| {
        format!(
            "sandbox `{}` cannot prepare the status channel {}: {}",
            display_safe(&profile.name, false),
            display_safe(&channel.display().to_string(), false),
            display_safe(&e, false)
        )
    })?;
    push_bind(&mut args, &channel, false);
    if profile.mask_sockets {
        for path in socket_masks(vars) {
            push_mask(&mut args, &path);
        }
    }
    if profile.protect_repo {
        for path in protect_paths(&writable) {
            // A socket is masked, not bound read-only: a read-only mount does
            // not stop a client from connecting to it.
            if std::fs::symlink_metadata(&path)
                .is_ok_and(|meta| std::os::unix::fs::FileTypeExt::is_socket(&meta.file_type()))
            {
                push_mask(&mut args, &path);
            } else {
                push_self_bind(&mut args, &path);
            }
        }
    }
    if profile.devices {
        // The recursive read-only bind above covers the host's /dev and
        // /proc; these private mounts replace them after it, and only make
        // sense under bubblewrap (the help says as much).
        args.push("--dev".to_string());
        args.push("/dev".to_string());
        args.push("--proc".to_string());
        args.push("/proc".to_string());
    }
    args.push("--chdir".to_string());
    args.push(vars.dir.to_string());
    for extra in &profile.extra_args {
        args.push(expand(extra, vars));
    }
    // Set the filter up last: every earlier failure leaves the host untouched.
    let filtering = if filtered {
        Some(filter::setup(root, profile, vars)?)
    } else {
        None
    };
    if let Some(plan) = &filtering {
        // The allowlisted names resolve without DNS; connections are still
        // filtered by destination address.
        args.push("--ro-bind".to_string());
        args.push(plan.hosts.display().to_string());
        args.push("/etc/hosts".to_string());
    }
    // Each declared port is reached over a unix socket, not by sharing the
    // network namespace: `--share-net` would hand the worker the host's whole
    // network (every service, every interface), while the hole must be exactly
    // the ports named in the profile. `spawn_bridge` has already created the
    // socket files; bind them writable after the read-only state bind, for
    // the reason given above.
    // The bridge runs inside the sandbox, so it is the worker's own `MX_BIN`
    // that must start it: that variable is the mx that owns the worker, and it
    // is the only path guaranteed to exist inside the sandbox. Quoted, because
    // a checkout path can hold spaces. Read once: it is the same for every port.
    let mx = if std::env::var("MX_BIN").is_ok_and(|v| !v.trim().is_empty()) {
        "\"$MX_BIN\""
    } else {
        "mx"
    };
    let mut prefix = String::new();
    for port in &profile.loopback {
        let socket = bridge_socket(root, vars.session, *port);
        push_bind(&mut args, &socket, false);
        prefix.push_str(&format!(
            "{} sandbox bridge-in --socket {} --port {} >/dev/null 2>&1 & ",
            mx,
            shell_quote(&socket.display().to_string()),
            port
        ));
    }
    // A memory limit is enforced through the host's cgroup v2 hierarchy, not
    // through bubblewrap (which only does mounts). Set the cap up here, before
    // tmux starts; the caller moves the worker's pid into the returned cgroup.
    // Best effort: `setup_memory` returns `None` and logs a warning when cgroup
    // v2 is unavailable, so the worker still starts, just unlimited.
    let cgroup = setup_memory(root, vars.session, profile.memory_mb);
    Ok(Some(Resolved {
        name: profile.name.clone(),
        args,
        netns: filtering.map(|plan| plan.netns),
        prefix,
        cgroup,
    }))
}

/// `memory.max` value in bytes for a limit expressed in mebibytes.
///
/// Pure so the byte computation is unit-testable without a cgroup hierarchy.
/// Saturates instead of overflowing on an absurd limit.
pub fn memory_max_bytes(memory_mb: u64) -> u64 {
    memory_mb.saturating_mul(1024 * 1024)
}

/// The cgroup v2 unified hierarchy root, or `None` when this host is not v2.
///
/// `MX_CGROUP_ROOT` overrides the mount point (tests and hosts that delegate a
/// subtree); the default is the standard `/sys/fs/cgroup`. A v2 unified mount
/// has a `cgroup.controllers` file at its root; a v1 host has per-controller
/// directories instead, which this code does not drive.
fn cgroup_root() -> Option<PathBuf> {
    let base = std::env::var_os("MX_CGROUP_ROOT")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/sys/fs/cgroup"));
    if base.join("cgroup.controllers").is_file() {
        Some(base)
    } else {
        None
    }
}

/// Per-project cgroup directory: every worker of one project hangs under it.
///
/// The project name is hashed so the path is short and stable across runs;
/// worker cgroups are named after the (unique) session under it.
fn project_cgroup_dir(root: &Path) -> PathBuf {
    let hash = crate::util::fnv1a(&root.display().to_string()) as u32;
    cgroup_root()
        .unwrap_or_else(|| PathBuf::from("/sys/fs/cgroup"))
        .join(format!("mx-{:08x}", hash))
}

fn worker_cgroup_dir(root: &Path, session: &str) -> PathBuf {
    project_cgroup_dir(root).join(session)
}

/// Create the worker's cgroup and cap its memory at `memory_mb`.
///
/// Returns the cgroup directory on success, or `None` when no limit was asked
/// for or the host cannot provide one. Every failure path logs a warning and
/// returns `None`: a memory cap is an optimisation against exhaustion, never a
/// reason to refuse to start a worker.
fn setup_memory(root: &Path, session: &str, memory_mb: Option<u64>) -> Option<PathBuf> {
    let memory_mb = memory_mb?;
    if cgroup_root().is_none() {
        let base = std::env::var_os("MX_CGROUP_ROOT")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/sys/fs/cgroup"));
        crate::log::warning(
            "sandbox",
            &format!(
                "memory limit: no cgroup v2 hierarchy at {}; {} runs unlimited",
                display_safe(&base.display().to_string(), false),
                display_safe(session, false)
            ),
        );
        return None;
    }
    let project = project_cgroup_dir(root);
    let worker = worker_cgroup_dir(root, session);
    if let Err(e) = create_cgroup(&project, &worker, memory_mb) {
        crate::log::warning(
            "sandbox",
            &format!(
                "memory limit: cannot set memory.max={}MB for {}: {}; running unlimited",
                memory_mb,
                display_safe(session, false),
                display_safe(&e, false)
            ),
        );
        // A half-created worker cgroup would block a later `mkdir`; drop it.
        let _ = std::fs::remove_dir(&worker);
        return None;
    }
    Some(worker)
}

/// mkdir the project and worker cgroups and write `memory.max`.
///
/// The memory controller must be enabled in the project cgroup's
/// `subtree_control` before the worker child can carry a `memory.max`; that
/// write is what makes the cap effective, and a failure there is fatal to the
/// attempt (the cap would silently do nothing).
fn create_cgroup(project: &Path, worker: &Path, memory_mb: u64) -> Result<(), String> {
    // The project directory holds only child cgroups, never processes, so the
    // "no internal processes" rule of cgroup v2 is satisfied.
    std::fs::create_dir_all(project).map_err(|e| {
        format!(
            "cannot create {}: {}",
            display_safe(&project.display().to_string(), false),
            e
        )
    })?;
    // Enable the memory controller for children. Idempotent: re-adding an
    // already-enabled controller is accepted by the kernel.
    std::fs::write(project.join("cgroup.subtree_control"), "+memory").map_err(|e| {
        format!(
            "cannot enable the memory controller in {}: {}",
            display_safe(&project.display().to_string(), false),
            e
        )
    })?;
    std::fs::create_dir_all(worker).map_err(|e| {
        format!(
            "cannot create {}: {}",
            display_safe(&worker.display().to_string(), false),
            e
        )
    })?;
    let max = memory_max_bytes(memory_mb).to_string();
    std::fs::write(worker.join("memory.max"), max).map_err(|e| {
        format!(
            "cannot write memory.max in {}: {}",
            display_safe(&worker.display().to_string(), false),
            e
        )
    })?;
    Ok(())
}

/// Move `pid` into the worker's cgroup so the harness and its children are
/// capped. Best effort: a failure logs a warning but leaves the worker running.
pub fn attach_pid(cgroup: &Path, pid: &str) {
    if let Err(e) = std::fs::write(cgroup.join("cgroup.procs"), pid) {
        crate::log::warning(
            "sandbox",
            &format!(
                "memory limit: cannot move pid {} into {}: {}; the worker runs uncapped",
                display_safe(pid, false),
                display_safe(&cgroup.display().to_string(), false),
                e
            ),
        );
    }
}

/// Remove a worker's cgroup when its session is killed.
///
/// `rmdir` on a cgroup directory removes the cgroup; it fails while processes
/// remain in it, which is the kernel refusing to drop a live cap. The project
/// directory is removed too once its last worker is gone. Best effort.
pub fn teardown_memory(root: &Path, session: &str) {
    if cgroup_root().is_none() {
        return;
    }
    let project = project_cgroup_dir(root);
    let _ = std::fs::remove_dir(worker_cgroup_dir(root, session));
    let _ = std::fs::remove_dir(&project);
}

/// Unix socket one loopback port is bridged through, outside the sandbox.
///
/// Predictable, because the host binds it before the sandbox starts and the
/// sandbox binds the same file inside: both sides must compute the same path.
/// The worker and the port keep two workers, and two ports of one worker,
/// apart.
///
/// The name is always `<runtime or tmp>/mx-sock-<uid>-<hash>-<port>.sock`:
/// sun_path holds 108 bytes, and a deep project root would overflow a socket
/// under the state directory. The hash covers the root and the session, so
/// two workers, two projects and two ports never share one file.
fn bridge_socket(root: &Path, session: &str, port: u16) -> PathBuf {
    let key = crate::util::fnv1a(&format!("{}:{}:{}", root.display(), session, port));
    let runtime = runtime_dir();
    let base = if runtime.is_empty() {
        std::env::temp_dir()
    } else {
        PathBuf::from(runtime)
    };
    base.join(format!("mx-sock-{}-{:x}-{}.sock", uid(), key, port))
}

/// A running `mx sandbox bridge-out` for one loopback port.
///
/// One bridge per port, because the socket path carries the port.
pub struct Bridge {
    pub socket: PathBuf,
}

impl Bridge {
    /// Remove the socket file.
    ///
    /// The detached `bridge-out` has no parent to watch, so this file is how
    /// it learns that its worker is gone: unlinking it makes the next accept
    /// return instead of relaying into a dead sandbox.
    pub fn kill(&self) {
        let _ = std::fs::remove_file(&self.socket);
    }
}

/// Remove every relay socket of one worker.
///
/// A `bridge-out` is detached and has no parent to watch, so the socket file is
/// its only stop signal: unlinking it makes the next accept return instead of
/// relaying into a sandbox that is gone. `kill` calls this because it holds no
/// `Bridge` handle from the spawn that created them.
pub fn kill_bridges(root: &Path, session: &str) {
    // The short-path spelling lives in a shared directory, so only this
    // worker's own file names are removed from it.
    let runtime = runtime_dir();
    let dir = if runtime.is_empty() {
        std::env::temp_dir()
    } else {
        PathBuf::from(runtime)
    };
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };
    let prefix = format!("mx-sock-{}-", uid());
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if !name.starts_with(&prefix) || !name.ends_with(".sock") {
            continue;
        }
        // The hash covers root, session and port: recompute it for the ports
        // this worker could have bridged rather than trusting the name.
        let Some(port) = name
            .strip_suffix(".sock")
            .and_then(|rest| rest.rsplit('-').next())
            .and_then(|value| value.parse::<u16>().ok())
        else {
            continue;
        };
        if bridge_socket(root, session, port) == entry.path() {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Start relaying `port` from the sandbox's loopback to the host's.
///
/// `mx sandbox bridge-out` binds the unix socket and dials the host's
/// `127.0.0.1:port` for each connection; inside the sandbox `bridge-in` turns
/// that socket back into a listener on the sandbox's own loopback. Only the
/// named ports cross, and only as TCP to the host loopback.
pub fn spawn_bridge(root: &Path, session: &str, port: u16) -> Result<Bridge, String> {
    let socket = bridge_socket(root, session, port);
    let dir = socket
        .parent()
        .expect("a socket path has a parent directory");
    crate::util::ensure_dir(dir).map_err(|e| {
        format!(
            "cannot create the bridge directory {}: {}",
            display_safe(&dir.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })?;
    // A socket file from a worker that died between spawn and kill would
    // make `UnixListener::bind` fail with EADDRINUSE.
    let _ = std::fs::remove_file(&socket);
    let binary = crate::mcpconfig::mx_binary();
    std::process::Command::new(&binary)
        .arg("sandbox")
        .arg("bridge-out")
        .arg("--socket")
        .arg(&socket)
        .arg("--port")
        .arg(port.to_string())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .process_group(0)
        .spawn()
        .map_err(|e| {
            format!(
                "cannot start the sandbox bridge for port {}: {}",
                port,
                display_safe(&e.to_string(), false)
            )
        })?;
    // `bwrap` refuses a `--bind` whose source does not exist, and it runs as
    // soon as tmux starts the session: wait for the child to create the socket
    // instead of letting the worker start against a mount that fails.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while !socket.exists() {
        if std::time::Instant::now() >= deadline {
            return Err(format!(
                "the sandbox bridge for port {} did not create {}",
                port,
                display_safe(&socket.display().to_string(), false)
            ));
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    Ok(Bridge { socket })
}

/// `mx sandbox bridge-out|bridge-in` — the two halves of a loopback hole.
///
/// `bridge-out` runs on the host: it binds a unix socket, accepts one
/// connection and relays it to the host's `127.0.0.1:port`. `bridge-in` runs
/// inside the sandbox: it listens on the sandbox's own loopback and relays each
/// connection over the socket. Neither is a general proxy: no other port and
/// no other destination is reachable through them.
pub fn bridge_main(args: &[String]) -> Result<i32, String> {
    let usage = "usage: mx sandbox bridge-out|bridge-in --socket PATH --port N";
    // A caller that hands over the whole tail of `mx sandbox bridge-out …`
    // includes the command word. It is not the mode.
    let args = match args.first() {
        Some(first) if first == "sandbox" => &args[1..],
        _ => args,
    };
    let mut mode: Option<&str> = None;
    let mut socket: Option<PathBuf> = None;
    let mut port: Option<u16> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--socket" => {
                i += 1;
                let Some(value) = args.get(i) else {
                    return Err(format!("--socket needs a path\n\n{usage}"));
                };
                if value.trim().is_empty() {
                    return Err(format!("--socket needs a path\n\n{usage}"));
                }
                socket = Some(PathBuf::from(value));
            }
            "--port" => {
                i += 1;
                let Some(value) = args.get(i) else {
                    return Err(format!("--port needs a number\n\n{usage}"));
                };
                port = Some(crate::config::parse_port(value)?);
            }
            other if mode.is_none() && !other.starts_with('-') => mode = Some(other),
            other => {
                return Err(format!(
                    "unexpected argument `{}` in `{}`",
                    display_safe(other, false),
                    usage
                ))
            }
        }
        i += 1;
    }
    let mode = mode.ok_or_else(|| usage.to_string())?;
    let socket = socket.ok_or_else(|| usage.to_string())?;
    let port = port.ok_or_else(|| usage.to_string())?;
    match mode {
        "bridge-out" => bridge_out(&socket, port),
        "bridge-in" => bridge_in(&socket, port),
        other => Err(format!(
            "unknown bridge mode `{}` (expected bridge-out or bridge-in)",
            display_safe(other, false)
        )),
    }
}

/// Host half: unix connections in, TCP connections to the host's loopback,
/// pumped both ways.
///
/// `accept` is non-blocking with a short sleep because the process is detached
/// and has no parent to watch: `Bridge::kill` unlinks the socket file, and
/// that disappearing file is the only signal it gets that its worker is gone.
///
/// It serves connections in a loop, one thread each, exactly as `bridge-in`
/// does: an HTTP client that pools and then reconnects would find no listener
/// behind the socket if the bridge exited after the first exchange.
fn bridge_out(socket: &Path, port: u16) -> Result<i32, String> {
    use std::io::ErrorKind;
    use std::os::unix::fs::PermissionsExt;
    let listener = std::os::unix::net::UnixListener::bind(socket).map_err(|e| {
        format!(
            "cannot listen on {}: {}",
            display_safe(&socket.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })?;
    // The socket is reachable by anything that can open the file; it must stay
    // the sandbox's alone.
    let _ = std::fs::set_permissions(socket, std::fs::Permissions::from_mode(0o600));
    listener.set_nonblocking(true).map_err(|e| {
        format!(
            "cannot listen on {}: {}",
            display_safe(&socket.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })?;
    loop {
        let stream = match listener.accept() {
            Ok((stream, _)) => stream,
            Err(e) if e.kind() == ErrorKind::WouldBlock => {
                if !socket.exists() {
                    return Ok(0);
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
                continue;
            }
            Err(e) => {
                return Err(format!(
                    "cannot accept on {}: {}",
                    display_safe(&socket.display().to_string(), false),
                    display_safe(&e.to_string(), false)
                ))
            }
        };
        // A stream accepted by a non-blocking listener keeps the flag on some
        // platforms, and a non-blocking pump would spin on WouldBlock.
        let _ = stream.set_nonblocking(false);
        std::thread::spawn(move || {
            let forwarded = match std::net::TcpStream::connect(("127.0.0.1", port)) {
                Ok(forwarded) => forwarded,
                // A provider that is not listening yet must not take the
                // bridge down with it: the harness retries, and so can we.
                Err(_) => return,
            };
            pump(stream, forwarded);
        });
    }
}

/// Sandbox half: a listener on the sandbox's own loopback, one unix
/// connection per TCP connection. Ends when the listener fails, which is what
/// a dead parent (`--die-with-parent`) looks like from here.
fn bridge_in(socket: &Path, port: u16) -> Result<i32, String> {
    let listener = std::net::TcpListener::bind(("127.0.0.1", port)).map_err(|e| {
        format!(
            "cannot listen on 127.0.0.1:{} inside the sandbox: {}",
            port,
            display_safe(&e.to_string(), false)
        )
    })?;
    loop {
        let (stream, _) = listener.accept().map_err(|e| {
            format!(
                "the bridge listener stopped on 127.0.0.1:{}: {}",
                port,
                display_safe(&e.to_string(), false)
            )
        })?;
        let path = socket.to_path_buf();
        std::thread::spawn(move || {
            if let Ok(remote) = std::os::unix::net::UnixStream::connect(&path) {
                pump(stream, remote);
            }
        });
    }
}

/// A stream that can be duplicated and shut down from either side.
/// `pump` is generic over the two ends because a bridge joins a TCP socket to
/// a unix socket in both directions.
trait Duplex: std::io::Read + std::io::Write + Send + Sized + 'static {
    fn dup(&self) -> std::io::Result<Self>;
    fn shut_down(&self);
}

impl Duplex for std::net::TcpStream {
    fn dup(&self) -> std::io::Result<Self> {
        self.try_clone()
    }

    fn shut_down(&self) {
        let _ = self.shutdown(std::net::Shutdown::Both);
    }
}

impl Duplex for std::os::unix::net::UnixStream {
    fn dup(&self) -> std::io::Result<Self> {
        self.try_clone()
    }

    fn shut_down(&self) {
        let _ = self.shutdown(std::net::Shutdown::Both);
    }
}

/// Copy both directions until either side closes.
///
/// When the direction on this thread ends, dropping the two streams closes
/// the sockets, so the other thread's copy fails on a closed descriptor
/// instead of waiting on a half-open connection.
fn pump<A: Duplex, B: Duplex>(a: A, b: B) {
    let (mut a_in, mut b_out) = match (a.dup(), b.dup()) {
        (Ok(a_in), Ok(b_out)) => (a_in, b_out),
        _ => return,
    };
    let up = std::thread::spawn(move || {
        let _ = std::io::copy(&mut a_in, &mut b_out);
    });
    let (mut a, mut b) = (a, b);
    let _ = std::io::copy(&mut b, &mut a);
    // One direction ended, so nothing more can be relayed: shutting both
    // sockets down is what releases the other thread. Without it the bridge
    // sits on a half-open connection until the harness exits.
    a.shut_down();
    b.shut_down();
    let _ = up.join();
}

/// Wrap an already quoted harness command. The command goes through a shell so
/// `bwrap` sees one process to exec, exactly as tmux did before.
pub fn wrap_command(binary: &str, args: &[String], command: &str) -> String {
    let mut parts = Vec::with_capacity(args.len() + 4);
    parts.push(shell_quote(binary));
    for arg in args {
        parts.push(shell_quote(arg));
    }
    parts.push("--".to_string());
    parts.push("/bin/sh".to_string());
    parts.push("-c".to_string());
    parts.push(shell_quote(command));
    parts.join(" ")
}

/// Wrap the already quoted harness command in a prepared network namespace.
/// `ip netns exec` keeps the veth route and the per-sandbox nftables rules
/// `filter::setup` installed; bubblewrap must not unshare the network again.
pub fn wrap_netns_command(netns: &str, binary: &str, args: &[String], command: &str) -> String {
    let mut parts = Vec::with_capacity(args.len() + 8);
    for part in ["ip", "netns", "exec", netns, binary] {
        parts.push(shell_quote(part));
    }
    for arg in args {
        parts.push(shell_quote(arg));
    }
    parts.push("--".to_string());
    parts.push("/bin/sh".to_string());
    parts.push("-c".to_string());
    parts.push(shell_quote(command));
    parts.join(" ")
}

/// Probe whether the wrapper can create a network namespace. Runs the same
/// binary a profile would use, so `doctor` and `spawn` agree.
pub fn network_isolation_available(binary: &str) -> bool {
    std::process::Command::new(binary)
        .args(["--unshare-net", "--ro-bind", "/", "/", "/bin/true"])
        .output()
        .map(|out| out.status.success())
        .unwrap_or(false)
}

/// `XDG_RUNTIME_DIR` (usually `/run/user/<uid>`) so a profile can mask the
/// sockets that live there with `{runtime}`. Empty when the session did not
/// set it, and an empty placeholder fails loudly instead of masking nothing.
pub fn runtime_dir() -> String {
    std::env::var("XDG_RUNTIME_DIR")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_default()
}

/// Directory holding the per-user tmux sockets.
///
/// The sandbox binds one socket file from it (see `socket_file`), never the
/// directory: the same folder holds every other tmux server the user runs.
pub fn socket_dir() -> Option<PathBuf> {
    // tmux places its per-user sockets under TMPDIR (usually /tmp) in a
    // directory named after the uid.
    let base = std::env::var_os("TMPDIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    Some(base.join(format!("tmux-{}", uid())))
}

/// The file this project's tmux server listens on.
///
/// Only this one socket is bound into a sandbox: the same directory holds the
/// `default` server and every other project's, and handing those to a worker
/// would let it drive the host's panes.
pub fn socket_file(socket: &str) -> Option<PathBuf> {
    let name = match socket.trim() {
        "" => "default",
        name => name,
    };
    if name.contains('/') {
        return None;
    }
    Some(socket_dir()?.join(name))
}

/// Host sockets that hand out privileges over the sandbox. The systemd/D-Bus
/// user bus runs commands on the host (`systemd-run --user` is a documented
/// sandbox escape), and a container daemon socket is a root shell for whoever
/// can reach it. Only paths that exist are masked, for the reason below.
fn socket_masks(vars: &Vars) -> Vec<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if !vars.runtime.is_empty() {
        candidates.push(PathBuf::from(vars.runtime).join("bus"));
        candidates.push(PathBuf::from(vars.runtime).join("systemd"));
    }
    candidates.push(PathBuf::from("/run/docker.sock"));
    candidates.push(PathBuf::from("/var/run/docker.sock"));
    candidates.push(PathBuf::from("/run/podman"));
    candidates.push(PathBuf::from("/run/containerd"));
    candidates.push(PathBuf::from("/run/dbus/system_bus_socket"));
    candidates.push(PathBuf::from("/run/snapd.socket"));
    let mut masks: Vec<PathBuf> = Vec::new();
    let mut seen: Vec<PathBuf> = Vec::new();
    for candidate in candidates {
        // /var/run is a symlink to /run on most systems, so two spellings can
        // name one socket. A path that does not resolve does not exist.
        let Ok(real) = candidate.canonicalize() else {
            continue;
        };
        if !seen.iter().any(|s| s == &real) {
            seen.push(real);
            masks.push(candidate);
        }
    }
    masks
}

/// Mount over `path` so nothing inside the sandbox can use it: a directory is
/// replaced by an empty tmpfs, anything else by /dev/null. Missing paths are
/// never masked: bubblewrap would create the mount point -- and leave a
/// device node behind in the directory on the host.
fn push_mask(args: &mut Vec<String>, path: &Path) {
    if path.is_dir() {
        args.push("--tmpfs".to_string());
    } else {
        args.push("--ro-bind".to_string());
        args.push("/dev/null".to_string());
    }
    args.push(path.display().to_string());
}

/// Bind `path` onto itself, read-only when `read_only` is set and read-write
/// otherwise. The path is rendered once and cloned for the source and the
/// destination, so a mount costs one `display()` rather than two.
fn push_bind(args: &mut Vec<String>, path: &Path, read_only: bool) {
    args.push(if read_only { "--ro-bind" } else { "--bind" }.to_string());
    let path = path.display().to_string();
    args.push(path.clone());
    args.push(path);
}

/// Mount `path` read-only over itself: the harness keeps reading it, and
/// cannot leave a modified copy behind.
fn push_self_bind(args: &mut Vec<String>, path: &Path) {
    push_bind(args, path, true);
}

/// Paths inside a writable directory that a worker must not be able to
/// rewrite: a hook or a git config is how somebody runs their own code on the
/// host the next time the user commits or fetches there, an env file smuggles
/// flags or secrets into the next tool that reads it, and `.ssh` or `.aws`
/// are the user's credentials. A socket found there is masked instead: a
/// read-only bind would not stop a client from connecting to it. The walk
/// stops at the top level of each writable directory, which is the repository
/// the user would run the next command in.
fn protect_paths(writable: &[PathBuf]) -> Vec<PathBuf> {
    use std::os::unix::fs::FileTypeExt;
    let mut out: Vec<PathBuf> = Vec::new();
    for dir in writable {
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                let sensitive = matches!(
                    name.as_ref(),
                    ".git" | ".mx" | ".ssh" | ".aws" | ".config" | ".gnupg" | ".kube"
                        | ".docker" | ".azure" | ".gcloud" | ".mcp.json"
                        // Per-harness MCP wiring and identity a sandboxed worker
                        // could otherwise rewrite for the next worker that reads it
                        // (.pi/mcp.json, .agents/mcp.json, .unharnessed/settings.json).
                        | ".agents" | ".pi" | ".opencode" | ".unharnessed" | ".jcode"
                ) || name.starts_with(".env");
                if sensitive {
                    push_unique(&mut out, entry.path());
                    continue;
                }
                if entry.file_type().is_ok_and(|kind| kind.is_socket()) {
                    out.push(entry.path());
                }
            }
        }
        // A worktree or submodule keeps `gitdir: ...` in a `.git` *file*, and
        // a repository without one has nothing to protect: `.exists()` below
        // drops the name that is not there.
        push_unique(&mut out, dir.join(".git"));
    }
    // A missing path would make bubblewrap create a mount point on the host.
    out.retain(|path| path.exists());
    out
}

/// Effective uid, read from /proc so mx needs no libc dependency.
pub fn uid() -> u32 {
    // The uid cannot change for the life of the process, so the status file is
    // parsed once and the result cached.
    static UID: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *UID.get_or_init(|| {
        std::fs::read_to_string("/proc/self/status")
            .ok()
            .and_then(|text| {
                text.lines()
                    .find_map(|line| line.strip_prefix("Uid:"))
                    .and_then(|rest| rest.split_whitespace().next())
                    .and_then(|value| value.parse().ok())
            })
            .unwrap_or(0)
    })
}

fn push_unique(list: &mut Vec<PathBuf>, path: PathBuf) {
    if !list.iter().any(|existing| existing == &path) {
        list.push(path);
    }
}

fn expand_path(template: &str, vars: &Vars) -> Result<PathBuf, String> {
    // `expand` substitutes `{home}` itself; the explicit check keeps the loud
    // failure for an unset HOME instead of a path that silently loses its
    // prefix.
    if template.contains("{home}") && vars.home.is_empty() {
        return Err(
            "HOME is not set; replace `{home}` with an absolute path in the sandbox profile"
                .to_string(),
        );
    }
    let expanded = expand(template, vars);
    if expanded.trim().is_empty() {
        return Err(format!(
            "sandbox path `{}` expanded to nothing",
            display_safe(template, false)
        ));
    }
    let path = PathBuf::from(expanded);
    let path = if path.is_absolute() {
        path
    } else {
        PathBuf::from(vars.root).join(path)
    };
    Ok(path)
}

/// Host-side network filter for `network = "filtered"`.
///
/// Each sandbox gets one network namespace, a veth pair to a host-side
/// masquerade, and one nftables table inside the namespace that allows TCP:443
/// to the addresses `allow_domains` resolved to. Loopback, RFC1918 and
/// link-local destinations are dropped, so an allowlisted name cannot be used
/// as a tunnel to a host service. Everything is per sandbox; teardown removes
/// the namespace, the links and the host table.
mod filter {
    use super::*;
    use std::fs;
    use std::process::Command;

    pub struct Plan {
        pub netns: String,
        pub hosts: PathBuf,
    }

    fn hash(root: &Path, session: &str) -> u32 {
        crate::util::fnv1a(&format!("{}:{}", root.display(), session)) as u32
    }

    fn netns_name(root: &Path, session: &str) -> String {
        format!("mxf{:08x}", hash(root, session))
    }

    fn host_link(root: &Path, session: &str) -> String {
        format!("mxh{:08x}", hash(root, session))
    }

    fn peer_link(root: &Path, session: &str) -> String {
        format!("mxp{:08x}", hash(root, session))
    }

    fn table(root: &Path, session: &str) -> String {
        format!("mx{:08x}", hash(root, session))
    }

    fn files_dir(root: &Path) -> PathBuf {
        crate::util::project_state_dir(root).join("netfilter")
    }

    /// Create the namespace and its rules. Any failure tears down what was
    /// already created and reports the command that failed; a half-installed
    /// filter must never let the harness start unfiltered.
    pub fn setup(
        root: &Path,
        profile: &crate::config::Sandbox,
        vars: &Vars,
    ) -> Result<Plan, String> {
        let ip = which("ip").ok_or_else(|| {
            format!(
                "sandbox `{}` wants network = \"filtered\", but `ip` is not on PATH",
                display_safe(&profile.name, false)
            )
        })?;
        let nft = which("nft").ok_or_else(|| {
            format!(
                "sandbox `{}` wants network = \"filtered\", but `nft` is not on PATH",
                display_safe(&profile.name, false)
            )
        })?;
        let dir = files_dir(root);
        crate::util::ensure_dir(&dir).map_err(|e| {
            format!(
                "cannot create {}: {}",
                display_safe(&dir.display().to_string(), false),
                display_safe(&e.to_string(), false)
            )
        })?;
        let netns = netns_name(root, vars.session);
        let plan = Plan {
            hosts: dir.join(format!("{}.hosts", netns)),
            netns,
        };
        if let Err(e) = install(root, profile, vars, &ip, &nft, &dir, &plan) {
            teardown_network(root, vars.session);
            return Err(e);
        }
        Ok(plan)
    }

    fn install(
        root: &Path,
        profile: &crate::config::Sandbox,
        vars: &Vars,
        ip: &Path,
        nft: &Path,
        dir: &Path,
        plan: &Plan,
    ) -> Result<(), String> {
        let base = hash(root, vars.session);
        let third = ((base >> 16) & 0xff) as u8;
        let block = ((base >> 8) & 0xfc) as u8;
        let host_ip = format!("100.64.{}.{}", third, block + 1);
        let peer_ip = format!("100.64.{}.{}", third, block + 2);
        let subnet = format!("100.64.{}.{}/30", third, block);
        let host = host_link(root, vars.session);
        let peer = peer_link(root, vars.session);
        // `resolved` keeps the (domain, address) pairs the hosts file needs;
        // `addresses` is the same IPs deduplicated across every domain, built
        // in one pass with a set so no IP is cloned a second time.
        let mut resolved: Vec<(String, String)> = Vec::new();
        let mut addresses: Vec<String> = Vec::new();
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        for domain in &profile.allow_domains {
            for address in resolve_ipv4(domain) {
                if !resolved.iter().any(|(d, a)| d == domain && a == &address) {
                    resolved.push((domain.clone(), address.clone()));
                }
                if seen.insert(address.clone()) {
                    addresses.push(address);
                }
            }
        }
        let mut hosts = String::from("127.0.0.1 localhost\n::1 localhost\n");
        for (domain, address) in &resolved {
            hosts.push_str(&format!("{} {}\n", address, domain));
        }
        fs::write(&plan.hosts, hosts).map_err(|e| {
            format!(
                "cannot write {}: {}",
                display_safe(&plan.hosts.display().to_string(), false),
                display_safe(&e.to_string(), false)
            )
        })?;
        let resolvers = host_resolvers();
        let mut rules = String::new();
        rules.push_str(&format!(
            "table inet {} {{\n  chain output {{\n    type filter hook output priority 0; policy drop;\n",
            table(root, vars.session)
        ));
        rules.push_str("    oifname \"lo\" accept\n    ct state established,related accept\n");
        // DNS first: the private-network drop below would otherwise swallow
        // the allowed resolvers, and with them every name lookup.
        if !resolvers.is_empty() {
            let set = resolvers.join(", ");
            rules.push_str(&format!(
                "    udp dport 53 ip daddr {{ {} }} accept\n    tcp dport 53 ip daddr {{ {} }} accept\n",
                set, set
            ));
        }
        rules.push_str("    ip daddr { 127.0.0.0/8, 10.0.0.0/8, 172.16.0.0/12, 192.168.0.0/16, 169.254.0.0/16 } drop\n");
        if !addresses.is_empty() {
            rules.push_str(&format!(
                "    tcp dport 443 ip daddr {{ {} }} accept\n",
                addresses.join(", ")
            ));
        }
        rules.push_str("  }\n}\n");
        let rules_path = dir.join(format!("{}.nft", plan.netns));
        fs::write(&rules_path, rules).map_err(|e| {
            format!(
                "cannot write {}: {}",
                display_safe(&rules_path.display().to_string(), false),
                display_safe(&e.to_string(), false)
            )
        })?;
        let nat = format!(
            "table ip {}_nat {{\n  chain postrouting {{\n    type nat hook postrouting priority srcnat; policy accept;\n    ip saddr {} masquerade\n  }}\n}}\n",
            table(root, vars.session),
            subnet
        );
        let nat_path = dir.join(format!("{}.nat.nft", plan.netns));
        fs::write(&nat_path, nat).map_err(|e| {
            format!(
                "cannot write {}: {}",
                display_safe(&nat_path.display().to_string(), false),
                display_safe(&e.to_string(), false)
            )
        })?;

        let forwarding_was_off = fs::read_to_string("/proc/sys/net/ipv4/ip_forward")
            .map(|value| value.trim() == "0")
            .unwrap_or(false);
        if forwarding_was_off {
            fs::write("/proc/sys/net/ipv4/ip_forward", "1").map_err(|e| {
                format!(
                    "sandbox `{}` wants network = \"filtered\", but IPv4 forwarding is off and cannot be enabled: {}",
                    display_safe(&profile.name, false),
                    display_safe(&e.to_string(), false)
                )
            })?;
            // Teardown restores the previous state; without this marker it
            // would not know that it was the one that turned it on.
            fs::write(dir.join(format!("{}.forward", plan.netns)), "1").map_err(|e| {
                format!(
                    "cannot record the IPv4 forwarding state in {}: {}",
                    display_safe(&dir.display().to_string(), false),
                    display_safe(&e.to_string(), false)
                )
            })?;
        }

        run(ip, &["netns", "add", plan.netns.as_str()])?;
        run(
            ip,
            &[
                "link",
                "add",
                host.as_str(),
                "type",
                "veth",
                "peer",
                "name",
                peer.as_str(),
            ],
        )?;
        run(
            ip,
            &["link", "set", peer.as_str(), "netns", plan.netns.as_str()],
        )?;
        run(
            ip,
            &[
                "addr",
                "add",
                &format!("{}/30", host_ip),
                "dev",
                host.as_str(),
            ],
        )?;
        run(ip, &["link", "set", host.as_str(), "up"])?;
        run(
            ip,
            &[
                "netns",
                "exec",
                plan.netns.as_str(),
                "ip",
                "addr",
                "add",
                &format!("{}/30", peer_ip),
                "dev",
                peer.as_str(),
            ],
        )?;
        run(
            ip,
            &[
                "netns",
                "exec",
                plan.netns.as_str(),
                "ip",
                "link",
                "set",
                peer.as_str(),
                "up",
            ],
        )?;
        run(
            ip,
            &[
                "netns",
                "exec",
                plan.netns.as_str(),
                "ip",
                "link",
                "set",
                "lo",
                "up",
            ],
        )?;
        run(
            ip,
            &[
                "netns",
                "exec",
                plan.netns.as_str(),
                "ip",
                "route",
                "add",
                "default",
                "via",
                &host_ip,
            ],
        )?;
        run(nft, &["-f", nat_path.to_str().unwrap_or("")])?;
        run(
            ip,
            &[
                "netns",
                "exec",
                plan.netns.as_str(),
                nft.to_str().unwrap_or("nft"),
                "-f",
                rules_path.to_str().unwrap_or(""),
            ],
        )?;
        Ok(())
    }

    fn resolve_ipv4(domain: &str) -> Vec<String> {
        let Ok(out) = Command::new("getent").args(["ahosts", domain]).output() else {
            return Vec::new();
        };
        if !out.status.success() {
            return Vec::new();
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let mut addresses = Vec::new();
        for line in text.lines() {
            let Some(first) = line.split_whitespace().next() else {
                continue;
            };
            if first.parse::<std::net::Ipv4Addr>().is_ok()
                && !addresses.contains(&first.to_string())
            {
                addresses.push(first.to_string());
            }
        }
        addresses
    }

    /// Nameservers a sandbox may query. A loopback resolver belongs to the
    /// host namespace, so inside the sandbox it would point at the sandbox's
    /// own loopback; those entries are skipped.
    fn host_resolvers() -> Vec<String> {
        let mut out = Vec::new();
        if let Ok(text) = fs::read_to_string("/etc/resolv.conf") {
            for line in text.lines() {
                let Some(rest) = line.trim().strip_prefix("nameserver") else {
                    continue;
                };
                let Some(address) = rest.split_whitespace().next() else {
                    continue;
                };
                if address.parse::<std::net::Ipv4Addr>().is_ok()
                    && !address.starts_with("127.")
                    && !out.iter().any(|a: &String| a == address)
                {
                    out.push(address.to_string());
                }
            }
        }
        out
    }

    fn run(binary: &Path, args: &[&str]) -> Result<(), String> {
        let out = Command::new(binary).args(args).output().map_err(|e| {
            format!(
                "cannot run {}: {}",
                display_safe(&binary.display().to_string(), false),
                display_safe(&e.to_string(), false)
            )
        })?;
        if out.status.success() {
            return Ok(());
        }
        Err(format!(
            "network = \"filtered\" needs CAP_NET_ADMIN; `{} {}` failed: {}",
            display_safe(&binary.display().to_string(), false),
            display_safe(&args.join(" "), false),
            display_safe(String::from_utf8_lossy(&out.stderr).trim(), false)
        ))
    }

    /// Remove one sandbox's namespace, links and host table. Best effort: the
    /// namespace may already be gone after a reboot.
    pub fn teardown_network(root: &Path, session: &str) {
        let netns = netns_name(root, session);
        let dir = files_dir(root);
        // A shared or isolated profile never wrote the marker file, so skip
        // the subprocesses entirely; only a filtered sandbox has state here.
        if !dir.join(format!("{}.hosts", netns)).exists() {
            return;
        }
        // Forwarding was switched on for this sandbox, and only this one: the
        // marker says mx was the one that turned it on, so put the host back
        // the way it was instead of leaving it routing for every later
        // namespace.
        if dir.join(format!("{}.forward", netns)).exists() {
            let _ = fs::write("/proc/sys/net/ipv4/ip_forward", "0");
        }
        if let Some(ip) = which("ip") {
            let _ = Command::new(&ip).args(["netns", "del", &netns]).output();
            let _ = Command::new(&ip)
                .args(["link", "del", &host_link(root, session)])
                .output();
        }
        if let Some(nft) = which("nft") {
            let _ = Command::new(&nft)
                .args([
                    "delete",
                    "table",
                    "ip",
                    &format!("{}_nat", table(root, session)),
                ])
                .output();
        }
        for suffix in ["nft", "nat.nft", "hosts", "forward"] {
            let _ = fs::remove_file(dir.join(format!("{}.{}", netns, suffix)));
        }
    }

    /// Probe the host once, without leaving anything behind: `mx doctor` uses
    /// this to say whether a filtered profile can start at all.
    pub fn filter_probe() -> Result<(), String> {
        let ip = which("ip").ok_or("`ip` is not on PATH")?;
        if which("nft").is_none() {
            return Err("`nft` is not on PATH".to_string());
        }
        let name = format!("mxprobe{}", std::process::id() % 100_000);
        run(&ip, &["netns", "add", &name])?;
        let _ = run(&ip, &["netns", "del", &name]);
        Ok(())
    }
}

pub use filter::{filter_probe, teardown_network};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    fn vars<'a>(dir: &'a str, root: &'a str) -> Vars<'a> {
        Vars {
            name: "audit",
            task: "x",
            dir,
            session: "mx-audit",
            orchestrator: "main",
            parent: "lead",
            root,
            brief: "",
            mcp_args: &[],
            prime_session_file: "",
            prime_session_id: "",
            home: "/home/tester",
            uid: "1000",
            runtime: "/run/user/1000",
            objective: "",
            objective_text: "",
            model: "",
        }
    }

    fn config_with(
        read_only: Vec<&str>,
        writable: Vec<&str>,
        network: crate::config::NetworkMode,
    ) -> Config {
        let mut cfg = Config::default();
        cfg.sandboxes.push(crate::config::Sandbox {
            name: "strict".into(),
            command: "bwrap".into(),
            read_only: read_only.into_iter().map(str::to_string).collect(),
            writable: writable.into_iter().map(str::to_string).collect(),
            network,
            allow_domains: Vec::new(),
            loopback: Vec::new(),
            devices: true,
            unshare_user: true,
            unshare_cgroup: true,
            mask_sockets: false,
            protect_repo: false,
            memory_mb: None,
            extra_args: vec!["--clearenv".into()],
        });
        cfg
    }

    #[test]
    fn memory_max_bytes_converts_mib_to_bytes() {
        assert_eq!(memory_max_bytes(0), 0);
        assert_eq!(memory_max_bytes(1), 1024 * 1024);
        assert_eq!(memory_max_bytes(2048), 2048 * 1024 * 1024);
        // A saturating multiply must not wrap on an absurd limit.
        assert_eq!(memory_max_bytes(u64::MAX), u64::MAX);
    }

    #[test]
    fn create_cgroup_writes_memory_max_and_enables_the_controller() {
        // `create_cgroup` is the filesystem half of the cap and does not read
        // the environment, so it can be exercised on a temp directory.
        let root = crate::util::TempRoot::new("cgroup");
        let base = root.path().join("cgroup");
        std::fs::create_dir_all(&base).unwrap();
        let project = base.join("mx-00000001");
        let worker = project.join("mx-test");
        create_cgroup(&project, &worker, 512).unwrap();
        // The cap is the byte count, and the controller is enabled for the
        // child before its memory.max is written.
        assert_eq!(
            std::fs::read_to_string(worker.join("memory.max")).unwrap(),
            (512 * 1024 * 1024).to_string()
        );
        assert_eq!(
            std::fs::read_to_string(project.join("cgroup.subtree_control")).unwrap(),
            "+memory"
        );
    }

    #[test]
    fn no_memory_limit_means_no_cgroup() {
        // Without a limit the setup is a no-op on any host: the worker runs
        // exactly as it did before memory limits existed.
        assert!(setup_memory(Path::new("/tmp"), "mx-x", None).is_none());
    }

    #[test]
    fn empty_and_none_disable_the_sandbox() {
        let cfg = Config::default();
        let v = vars("/tmp", "/tmp");
        assert!(wrap(Path::new("/tmp"), &cfg, "", &v, None)
            .unwrap()
            .is_none());
        assert!(wrap(Path::new("/tmp"), &cfg, "none", &v, None)
            .unwrap()
            .is_none());
    }

    #[test]
    fn unknown_profile_lists_the_configured_ones() {
        let cfg = config_with(vec!["/"], vec!["{dir}"], crate::config::NetworkMode::Shared);
        let v = vars("/tmp", "/tmp");
        let err = wrap(Path::new("/tmp"), &cfg, "missing", &v, None).unwrap_err();
        assert!(err.contains("strict"), "{err}");
    }

    #[test]
    fn empty_read_only_paths_fail_before_tmux() {
        let cfg = config_with(vec![], vec!["{dir}"], crate::config::NetworkMode::Shared);
        let v = vars("/tmp", "/tmp");
        let err = wrap(Path::new("/tmp"), &cfg, "strict", &v, None).unwrap_err();
        assert!(err.contains("read_only"), "{err}");
    }

    #[test]
    fn an_empty_filtered_allowlist_is_network_isolation() {
        let mut cfg = config_with(
            vec!["/"],
            vec!["{dir}"],
            crate::config::NetworkMode::Filtered,
        );
        cfg.sandboxes[0].allow_domains.clear();
        let v = vars("/tmp", "/tmp");
        let resolved = wrap(Path::new("/tmp"), &cfg, "strict", &v, None)
            .unwrap()
            .expect("a profile is configured");
        assert!(resolved.args.contains(&"--unshare-net".to_string()));
        assert!(resolved.netns.is_none());
    }

    #[test]
    fn the_state_directory_is_never_writable() {
        // `.mx` is read-only: a worker that could rewrite its record
        // could clear its own `mx_tools` policy. The one exception is each
        // harness's own state directory (OMP conversations, the jcode daemon
        // socket), which is a per-worker path bound *after* the read-only
        // bind, plus the caller's own status channel.
        let root = crate::util::TempRoot::new("state-ro");
        let dir = root.join("work");
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = config_with(vec!["/"], vec!["{dir}"], crate::config::NetworkMode::Shared);
        let v = vars(dir.to_str().unwrap(), root.path().to_str().unwrap());
        let resolved = wrap(root.as_path(), &cfg, "strict", &v, None)
            .unwrap()
            .expect("a profile is configured");
        let state = crate::util::project_state_dir(root.as_path());
        let args: Vec<&str> = resolved.args.iter().map(String::as_str).collect();
        // The state directory itself is mounted read-only, never read-write.
        assert!(
            args.windows(3)
                .any(|w| w[0] == "--ro-bind" && w[1] == state.display().to_string()),
            "{:?}",
            resolved.args
        );
        assert!(
            !args
                .windows(3)
                .any(|w| w[0] == "--bind" && w[1] == state.display().to_string()),
            "the state directory itself must stay read-only: {:?}",
            resolved.args
        );
        // Every writable entry under it is a per-worker path: the harness state
        // directories this session owns, or this worker's own status channel.
        let channel = crate::registry::status_channel(root.as_path(), v.name);
        for pair in args.windows(3) {
            if pair[0] != "--bind" {
                continue;
            }
            let path = std::path::Path::new(pair[1]);
            if !path.starts_with(&state) {
                continue;
            }
            let allowed = crate::harness::state_paths(root.as_path(), v.session)
                .iter()
                .any(|per_worker| path == per_worker.as_path())
                || path == channel.as_path();
            assert!(
                allowed,
                "{} is writable but is not a per-worker path: {:?}",
                path.display(),
                resolved.args
            );
        }
    }

    #[test]
    fn per_worker_state_dirs_are_bound_after_the_read_only_state_bind() {
        // bwrap applies mounts in argument order, so a writable bind of a
        // child of the state directory only takes effect after the recursive
        // read-only bind of the state directory itself.
        let root = crate::util::TempRoot::new("state-bind");
        let work = root.join("work");
        std::fs::create_dir_all(&work).unwrap();
        let cfg = config_with(vec!["/"], vec!["{dir}"], crate::config::NetworkMode::Shared);
        let v = vars(work.to_str().unwrap(), root.path().to_str().unwrap());
        let resolved = wrap(root.as_path(), &cfg, "strict", &v, None)
            .unwrap()
            .expect("a profile is configured");
        let state = crate::util::project_state_dir(root.as_path());
        let state_text = state.display().to_string();
        // Both lookups scan argument *triples*: `--ro-bind` and `--bind` are
        // flags, so a bare `position` would stop at the first unrelated
        // mount (the read-only root, the worker's own directory).
        let state_ro = resolved
            .args
            .windows(3)
            .position(|w| w[0] == "--ro-bind" && w[1] == state_text)
            .expect("the state directory is mounted read-only");
        for path in crate::harness::state_paths(root.as_path(), v.session) {
            let text = path.display().to_string();
            let bind = resolved
                .args
                .windows(3)
                .position(|w| w[0] == "--bind" && w[1] == text)
                .unwrap_or_else(|| panic!("{text} is not bound: {:?}", resolved.args));
            assert!(
                bind > state_ro,
                "{text} is bound before the state directory: {:?}",
                resolved.args
            );
            assert!(path.is_dir(), "{} was not created on the host", text);
        }
    }

    #[test]
    fn a_loopback_port_binds_a_socket_and_prefixes_the_bridge() {
        let root = crate::util::TempRoot::new("loopback");
        let work = root.join("work");
        std::fs::create_dir_all(&work).unwrap();
        // Shared networking keeps this off the `bwrap --unshare-net` probe;
        // the bind and the prefix do not depend on the network mode.
        let mut cfg = config_with(vec!["/"], vec!["{dir}"], crate::config::NetworkMode::Shared);
        cfg.sandboxes[0].loopback = vec![8080];
        let v = vars(work.to_str().unwrap(), root.path().to_str().unwrap());
        let resolved = wrap(root.as_path(), &cfg, "strict", &v, None)
            .unwrap()
            .expect("a profile is configured");
        let socket = bridge_socket(root.as_path(), v.session, 8080);
        let text = socket.display().to_string();
        assert!(
            resolved
                .args
                .windows(3)
                .any(|w| w[0] == "--bind" && w[1] == text && w[2] == text),
            "the bridge socket is not bound writable: {:?}",
            resolved.args
        );
        // One bridge per port, started before the harness, silenced.
        assert!(
            resolved
                .prefix
                .contains(&format!("sandbox bridge-in --socket {} --port 8080", text)),
            "{:?}",
            resolved.prefix
        );
        assert!(
            resolved.prefix.ends_with("2>&1 & "),
            "{:?}",
            resolved.prefix
        );
        // The prefix is prepended to the harness command, so it ends in `&`
        // and leaves the command itself intact.
        assert!(
            resolved.prefix.trim_end().ends_with('&'),
            "{:?}",
            resolved.prefix
        );
        // The socket's name is short enough for sun_path (108 bytes) even
        // when the project root is long.
        assert!(text.len() < 108, "{text}");
    }

    #[test]
    fn without_loopback_the_wrapper_is_unchanged() {
        // A profile without `loopback` must produce no prefix and no extra
        // bind: the bridge is the only new thing, and it must stay invisible
        // when it is not asked for.
        let root = crate::util::TempRoot::new("no-loopback");
        let work = root.join("work");
        std::fs::create_dir_all(&work).unwrap();
        let cfg = config_with(vec!["/"], vec!["{dir}"], crate::config::NetworkMode::Shared);
        let v = vars(work.to_str().unwrap(), root.path().to_str().unwrap());
        let resolved = wrap(root.as_path(), &cfg, "strict", &v, None)
            .unwrap()
            .expect("a profile is configured");
        assert!(resolved.prefix.is_empty(), "{:?}", resolved.prefix);
        assert!(
            !resolved.args.iter().any(|a| a.contains("bridge-in")),
            "{:?}",
            resolved.args
        );
    }

    #[test]
    fn a_netns_prefix_quotes_every_argument() {
        let command = wrap_netns_command(
            "mxf1",
            "bwrap",
            &["--die-with-parent".to_string()],
            "echo hi",
        );
        assert!(
            command.starts_with("ip netns exec mxf1 bwrap --die-with-parent"),
            "{command}"
        );
        assert!(command.ends_with("-- /bin/sh -c 'echo hi'"), "{command}");
    }

    #[test]
    fn wrapper_keeps_the_harness_in_one_shell() {
        let args = vec!["--die-with-parent".to_string(), "--dev".to_string()];
        let command = wrap_command("bwrap", &args, "claude 'fix it'");
        assert_eq!(
            command,
            "bwrap --die-with-parent --dev -- /bin/sh -c 'claude '\\''fix it'\\'''"
        );
    }

    #[test]
    fn fresh_dev_and_proc_mount_after_the_recursive_root_bind() {
        // bwrap applies mounts in argument order. Mounted before
        // `--ro-bind / /`, the fresh /dev and /proc were overwritten by the
        // host's copies, so the sandbox lost its devices and pid namespace.
        let cfg = config_with(vec!["/"], vec!["{dir}"], crate::config::NetworkMode::Shared);
        let v = vars("/tmp", "/tmp");
        let resolved = wrap(Path::new("/tmp"), &cfg, "strict", &v, None)
            .unwrap()
            .expect("a profile is configured");
        let ro = resolved.args.iter().position(|a| a == "--ro-bind").unwrap();
        let dev = resolved.args.iter().position(|a| a == "--dev").unwrap();
        let proc_mount = resolved.args.iter().position(|a| a == "--proc").unwrap();
        assert!(ro < dev && ro < proc_mount, "{:?}", resolved.args);
        assert!(dev < proc_mount, "{:?}", resolved.args);
    }

    #[test]
    fn nested_namespaces_come_from_the_profile() {
        let cfg = config_with(vec!["/"], vec!["{dir}"], crate::config::NetworkMode::Shared);
        let v = vars("/tmp", "/tmp");
        let resolved = wrap(Path::new("/tmp"), &cfg, "strict", &v, None)
            .unwrap()
            .expect("a profile is configured");
        assert!(resolved.args.contains(&"--unshare-user".to_string()));
        assert!(resolved.args.contains(&"--disable-userns".to_string()));
        assert!(resolved.args.contains(&"--unshare-cgroup-try".to_string()));
    }

    #[test]
    fn a_socket_mask_only_covers_an_existing_path() {
        // bubblewrap creates a missing mount point, so masking a path that
        // does not exist would leave a stray device node behind in the
        // worker's directory on the host.
        let dir = crate::util::TempRoot::new("mask");
        crate::util::ensure_dir(&dir).unwrap();
        let socket = dir.join("bus");
        assert!(!socket.exists());
        let mut v0 = vars("x", "x");
        v0.runtime = "";
        let mut args = Vec::new();
        for path in socket_masks(&v0) {
            // Whatever the host has, only existing paths may be masked.
            assert!(path.exists(), "{} does not exist", path.display());
            push_mask(&mut args, &path);
        }
        // With an empty runtime there is no `bus` to mask, and masking a
        // missing path is what leaves a stray device node on the host.
        assert!(!args.iter().any(|a| a.ends_with("bus")), "{args:?}");
        std::fs::write(&socket, b"x").unwrap();
        let mut v = vars("x", "x");
        v.runtime = dir.to_str().unwrap();
        let mut args = Vec::new();
        for path in socket_masks(&v) {
            push_mask(&mut args, &path);
        }
        assert!(args.contains(&"--ro-bind".to_string()), "{args:?}");
        assert!(args.contains(&socket.display().to_string()), "{args:?}");
    }

    #[test]
    fn protection_keeps_hooks_and_env_files_read_only() {
        let dir = crate::util::TempRoot::new("protect");
        crate::util::ensure_dir(&dir.join(".git/hooks")).unwrap();
        std::fs::write(dir.join(".git/config"), b"[core]\n").unwrap();
        std::fs::write(dir.join(".env"), b"SECRET=x\n").unwrap();
        std::fs::write(dir.join(".env.local"), b"SECRET=x\n").unwrap();
        std::fs::write(dir.join("notes.md"), b"# notes\n").unwrap();
        let protected = protect_paths(std::slice::from_ref(&*dir));
        assert!(protected.contains(&dir.join(".git")), "{protected:?}");
        assert!(protected.contains(&dir.join(".env")), "{protected:?}");
        assert!(
            protected.contains(&dir.join(".env.local")),
            "{protected:?}"
        );
        assert!(!protected.contains(&dir.join("notes.md")), "{protected:?}");
    }

    #[test]
    fn protection_covers_credentials_and_state_directories() {
        // The denylist is the worker's reach into the user's own files: each
        // of these is a way to run something on the host or to read a secret.
        let dir = crate::util::TempRoot::new("protect-more");
        for name in [
            ".mx",
            ".ssh",
            ".aws",
            ".config",
            ".gnupg",
            ".kube",
            // Per-harness MCP wiring and identity: a sandboxed worker must not
            // rewrite the file the next worker (or a plain session) reads.
            ".agents",
            ".pi",
            ".opencode",
            ".unharnessed",
            ".jcode",
        ] {
            crate::util::ensure_dir(&dir.join(name)).unwrap();
        }
        crate::util::ensure_dir(&dir.join("src")).unwrap();
        let protected = protect_paths(std::slice::from_ref(&*dir));
        for name in [
            ".mx",
            ".ssh",
            ".aws",
            ".config",
            ".gnupg",
            ".kube",
            ".agents",
            ".pi",
            ".opencode",
            ".unharnessed",
            ".jcode",
        ] {
            assert!(
                protected.contains(&dir.join(name)),
                "{name} is writable: {protected:?}"
            );
        }
        assert!(
            !protected.contains(&dir.join("src")),
            "an ordinary directory was protected: {protected:?}"
        );
    }

    #[test]
    fn a_socket_in_a_writable_directory_is_masked_not_bound() {
        // A read-only bind would not stop a client from connecting, so the
        // wrapper has to mask the socket instead.
        let dir = crate::util::TempRoot::new("protect-socket");
        crate::util::ensure_dir(&dir).unwrap();
        let socket = dir.join("daemon.sock");
        let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let protected = protect_paths(std::slice::from_ref(&*dir));
        assert!(protected.contains(&socket), "{protected:?}");
        let masked: Vec<String> = protected
            .iter()
            .filter(|path| {
                std::fs::symlink_metadata(path)
                    .is_ok_and(|meta| std::os::unix::fs::FileTypeExt::is_socket(&meta.file_type()))
            })
            .map(|path| path.display().to_string())
            .collect();
        assert_eq!(masked, vec![socket.display().to_string()], "{masked:?}");
    }

    #[test]
    fn a_worktree_git_file_is_protected() {
        let dir = crate::util::TempRoot::new("worktree");
        crate::util::ensure_dir(&dir).unwrap();
        std::fs::write(dir.join(".git"), b"gitdir: /elsewhere\n").unwrap();
        let protected = protect_paths(std::slice::from_ref(&*dir));
        assert!(protected.contains(&dir.join(".git")), "{protected:?}");
    }

    #[test]
    fn a_malformed_bridge_argument_is_an_error_not_a_panic() {
        // `bridge-out` is spawned by mx and its output goes to /dev/null, so a
        // bad argument has to come back as a message the parent can log.
        let cases: Vec<Vec<&str>> = vec![
            vec![],
            vec!["bridge-in"],
            vec!["bridge-in", "--socket", "/tmp/mx-bridge.sock"],
            vec!["bridge-out", "--port", "8080"],
            vec![
                "bridge-out",
                "--socket",
                "/tmp/mx-bridge.sock",
                "--port",
                "0",
            ],
            vec![
                "bridge-out",
                "--socket",
                "/tmp/mx-bridge.sock",
                "--port",
                "65536",
            ],
            vec![
                "bridge-out",
                "--socket",
                "/tmp/mx-bridge.sock",
                "--port",
                "http",
            ],
            vec!["bridge-out", "--socket"],
            vec!["bridge-out", "--port"],
            vec!["relay", "--socket", "/tmp/mx-bridge.sock", "--port", "8080"],
        ];
        for case in cases {
            let args: Vec<String> = case.iter().map(|s| s.to_string()).collect();
            assert!(bridge_main(&args).is_err(), "{case:?} was accepted");
        }
    }

    #[test]
    fn bridge_sockets_are_deterministic_and_per_worker() {
        let root = crate::util::TempRoot::new("bridge-socket");
        let mine = bridge_socket(root.as_path(), "mx-a", 8080);
        // The host and the sandbox compute this path separately; it has to be
        // the same file for both, and one file per worker and port.
        assert_eq!(mine, bridge_socket(root.as_path(), "mx-a", 8080));
        assert_ne!(mine, bridge_socket(root.as_path(), "mx-b", 8080));
        assert_ne!(mine, bridge_socket(root.as_path(), "mx-a", 9090));
        // The socket never lives under the project: sun_path holds 108 bytes
        // and a deep root would overflow it.
        assert!(
            mine
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(&format!("mx-sock-{}-", uid())),
            "{}",
            mine.display()
        );
        assert!(
            mine.file_name().unwrap().to_string_lossy().ends_with("-8080.sock"),
            "{}",
            mine.display()
        );
        assert!(mine.as_os_str().len() < 108, "{}", mine.display());
    }
}

#[cfg(test)]
mod socket_tests {
    use super::socket_file;

    #[test]
    fn a_socket_name_is_one_file_in_the_socket_dir() {
        let path = socket_file("mx-project-1a2b").unwrap();
        assert_eq!(path.file_name().unwrap(), "mx-project-1a2b");
        assert!(path
            .parent()
            .unwrap()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("tmux-"));
        assert_eq!(
            socket_file("").unwrap().file_name().unwrap(),
            "default",
            "the shared server's socket file is named default"
        );
        assert!(socket_file("../evil").is_none(), "a separator is refused");
    }
}

#[cfg(test)]
mod socket_bind_tests {
    use super::*;
    use crate::config::Config;

    fn profile() -> Config {
        let mut cfg = Config::default();
        cfg.sandboxes.push(crate::config::Sandbox {
            name: "box".into(),
            command: "bwrap".into(),
            read_only: vec!["/".into()],
            writable: Vec::new(),
            network: crate::config::NetworkMode::Shared,
            allow_domains: Vec::new(),
            loopback: Vec::new(),
            devices: true,
            unshare_user: true,
            unshare_cgroup: true,
            mask_sockets: false,
            protect_repo: false,
            memory_mb: None,
            extra_args: Vec::new(),
        });
        cfg
    }

    #[test]
    fn only_the_project_socket_is_bound_and_siblings_are_masked() {
        let root = crate::util::TempRoot::new("sock-bind");
        let work = root.join("work");
        std::fs::create_dir_all(&work).unwrap();
        let sockets = root.join("sockets");
        std::fs::create_dir_all(&sockets).unwrap();
        let mine = sockets.join("mx-project");
        let foreign = sockets.join("default");
        std::fs::write(&mine, "").unwrap();
        std::fs::write(&foreign, "").unwrap();
        let dir = work.display().to_string();
        let root_text = root.display().to_string();
        let vars = crate::config::Vars {
            name: "audit",
            task: "x",
            dir: &dir,
            session: "mx-audit",
            orchestrator: "main",
            parent: "",
            root: &root_text,
            brief: "",
            model: "",
            mcp_args: &[],
            prime_session_file: "",
            prime_session_id: "",
            home: "/home/tester",
            uid: "1000",
            runtime: "/run/user/1000",
            objective: "",
            objective_text: "",
        };
        let resolved = wrap(root.as_path(), &profile(), "box", &vars, Some(&mine))
            .unwrap()
            .expect("a profile must resolve");
        let args = resolved.args.join(" ");
        assert!(
            args.contains(&format!("--ro-bind {} {}", mine.display(), mine.display())),
            "this project's socket is not bound read-only: {args}"
        );
        assert!(
            !args.contains(&format!("--bind {} {}", mine.display(), mine.display())),
            "this project's socket must not be writable: {args}"
        );
        assert!(
            !args.contains(&format!(
                "--bind {} {}",
                sockets.display(),
                sockets.display()
            )),
            "the whole socket directory was handed to the sandbox: {args}"
        );
        assert!(
            args.contains(&format!("--ro-bind /dev/null {}", foreign.display())),
            "the default server's socket leaks in: {args}"
        );
    }

    #[test]
    fn a_long_project_root_keeps_the_bridge_socket_short() {
        // sun_path holds 108 bytes: the host binds this path and the sandbox
        // dials it, so both sides must compute the same short path whatever
        // the project root looks like.
        let root = crate::util::TempRoot::new("long-root");
        let deep = root.path().join("a/very/deep/project/root/that/keeps/going/and/going");
        std::fs::create_dir_all(&deep).unwrap();
        let socket = bridge_socket(&deep, "mx-a", 8080);
        let text = socket.display().to_string();
        assert!(text.len() < 108, "{text}");
        assert!(
            !text.starts_with(&crate::util::project_state_dir(&deep).display().to_string()),
            "the socket stayed under the project state directory: {text}"
        );
        // Still deterministic and still one file per worker and port.
        assert_eq!(socket, bridge_socket(&deep, "mx-a", 8080));
        assert_ne!(socket, bridge_socket(&deep, "mx-b", 8080));
        assert_ne!(socket, bridge_socket(&deep, "mx-a", 9090));
    }
}
