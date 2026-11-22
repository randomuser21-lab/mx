//! Bubblewrap profiles for workers.
//!
//! A profile names the paths a worker may read and write, plus how it reaches
//! the network. `mx` adds the mounts a worker genuinely needs (its cwd, the
//! read-only project state directory and the tmux socket), so a sandboxed
//! worker can still use the dashboard, its MCP wiring and nested mx calls
//! without being able to rewrite its record or its tool policy.
use crate::config::{expand, Config, Vars};
use crate::util::{display_safe, shell_quote, which};
use std::path::{Path, PathBuf};

#[derive(Debug)]
pub struct Resolved {
    pub name: String,
    pub args: Vec<String>,
    /// `Some` when the sandbox joins a prepared network namespace through
    /// `ip netns exec`; `args` are then the wrapper's arguments only.
    pub netns: Option<String>,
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
                "none configured; add [sandboxes.NAME] to .multiplexeur/config.toml".to_string()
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
        args.push("--ro-bind".to_string());
        args.push(path.display().to_string());
        args.push(path.display().to_string());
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
        args.push("--bind".to_string());
        args.push(path.display().to_string());
        args.push(path.display().to_string());
    }
    if let Some(socket) = socket_file {
        // The harness and its MCP children must reach this project's server.
        // The file exists by the time bwrap runs: the tmux server creates it
        // before executing the session command that contains this wrapper.
        args.push("--bind".to_string());
        args.push(socket.display().to_string());
        args.push(socket.display().to_string());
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
    // `.multiplexeur` is read-only even when a writable directory above it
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
    // The one exception is the caller's own status channel: a self-report
    // only, never the policy. Worker records stay unwritable.
    let channel = crate::registry::status_channel(root, vars.name);
    if let Some(parent) = channel.parent() {
        crate::util::ensure_dir(parent).map_err(|e| {
            format!(
                "sandbox `{}` cannot create the status channel {}: {}",
                display_safe(&profile.name, false),
                display_safe(&channel.display().to_string(), false),
                display_safe(&e.to_string(), false)
            )
        })?;
    }
    if !channel.exists() {
        let _ = std::fs::write(&channel, b"");
    }
    args.push("--bind".to_string());
    args.push(channel.display().to_string());
    args.push(channel.display().to_string());
    if profile.mask_sockets {
        for path in socket_masks(vars) {
            push_mask(&mut args, &path);
        }
    }
    if profile.protect_repo {
        for path in protect_paths(&writable) {
            push_self_bind(&mut args, &path);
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
    Ok(Some(Resolved {
        name: profile.name.clone(),
        args,
        netns: filtering.map(|plan| plan.netns),
    }))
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

/// Mount `path` read-only over itself: the harness keeps reading it, and
/// cannot leave a modified copy behind.
fn push_self_bind(args: &mut Vec<String>, path: &Path) {
    args.push("--ro-bind".to_string());
    args.push(path.display().to_string());
    args.push(path.display().to_string());
}

/// Files inside a writable directory that a worker must not be able to
/// rewrite: a hook or a git config is how somebody runs their own code on the
/// host the next time the user commits or fetches there, and an env file
/// smuggles flags or secrets into the next tool that reads it. The walk stops
/// at the top level of each writable directory, which is the repository the
/// user would run the next command in.
fn protect_paths(writable: &[PathBuf]) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for dir in writable {
        let git = dir.join(".git");
        if git.is_dir() {
            let hooks = git.join("hooks");
            if hooks.is_dir() {
                push_unique(&mut out, hooks);
            }
            let config = git.join("config");
            if config.is_file() {
                push_unique(&mut out, config);
            }
        } else if git.is_file() {
            // A worktree or submodule keeps `gitdir: ...` in a .git file;
            // rewriting it points git at a repository the worker controls.
            push_unique(&mut out, git);
        }
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if name == ".env" || name.starts_with(".env.") || name == ".mcp.json" {
                    push_unique(&mut out, entry.path());
                }
            }
        }
    }
    out
}

/// Effective uid, read from /proc so mx needs no libc dependency.
pub fn uid() -> u32 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|text| {
            text.lines()
                .find_map(|line| line.strip_prefix("Uid:"))
                .and_then(|rest| rest.split_whitespace().next())
                .and_then(|value| value.parse().ok())
        })
        .unwrap_or(0)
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
        crate::util::ensure_dir(&dir)
            .map_err(|e| {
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
        let mut resolved: Vec<(String, String)> = Vec::new();
        for domain in &profile.allow_domains {
            for address in resolve_ipv4(domain) {
                if !resolved.iter().any(|(d, a)| d == domain && a == &address) {
                    resolved.push((domain.clone(), address));
                }
            }
        }
        let mut hosts = String::from("127.0.0.1 localhost\n::1 localhost\n");
        for (domain, address) in &resolved {
            hosts.push_str(&format!("{} {}\n", address, domain));
        }
        fs::write(&plan.hosts, hosts)
            .map_err(|e| {
            format!(
                "cannot write {}: {}",
                display_safe(&plan.hosts.display().to_string(), false),
                display_safe(&e.to_string(), false)
            )
        })?;

        let mut addresses: Vec<String> = Vec::new();
        for (_, address) in &resolved {
            if !addresses.contains(address) {
                addresses.push(address.clone());
            }
        }
        let resolvers = host_resolvers();
        let mut rules = String::new();
        rules.push_str(&format!(
            "table inet {} {{\n  chain output {{\n    type filter hook output priority 0; policy drop;\n",
            table(root, vars.session)
        ));
        rules.push_str("    oifname \"lo\" accept\n    ct state established,related accept\n");
        rules.push_str("    ip daddr { 127.0.0.0/8, 10.0.0.0/8, 172.16.0.0/12, 192.168.0.0/16, 169.254.0.0/16 } drop\n");
        if !resolvers.is_empty() {
            let set = resolvers.join(", ");
            rules.push_str(&format!(
                "    udp dport 53 ip daddr {{ {} }} accept\n    tcp dport 53 ip daddr {{ {} }} accept\n",
                set, set
            ));
        }
        if !addresses.is_empty() {
            rules.push_str(&format!(
                "    tcp dport 443 ip daddr {{ {} }} accept\n",
                addresses.join(", ")
            ));
        }
        rules.push_str("  }\n}\n");
        let rules_path = dir.join(format!("{}.nft", plan.netns));
        fs::write(&rules_path, rules)
            .map_err(|e| {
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
        fs::write(&nat_path, nat)
            .map_err(|e| {
            format!(
                "cannot write {}: {}",
                display_safe(&nat_path.display().to_string(), false),
                display_safe(&e.to_string(), false)
            )
        })?;

        let forwarded = fs::read_to_string("/proc/sys/net/ipv4/ip_forward").unwrap_or_default();
        if forwarded.trim() == "0" {
            fs::write("/proc/sys/net/ipv4/ip_forward", "1").map_err(|e| {
                format!(
                    "sandbox `{}` wants network = \"filtered\", but IPv4 forwarding is off and cannot be enabled: {}",
                    display_safe(&profile.name, false),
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
        let out = Command::new(binary)
            .args(args)
            .output()
            .map_err(|e| {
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
        for suffix in ["nft", "nat.nft", "hosts"] {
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
            devices: true,
            unshare_user: true,
            unshare_cgroup: true,
            mask_sockets: false,
            protect_repo: false,
            extra_args: vec!["--clearenv".into()],
        });
        cfg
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
        let cfg = config_with(vec!["/"], vec!["{dir}"], crate::config::NetworkMode::Shared);
        let v = vars("/tmp", "/tmp");
        let resolved = wrap(Path::new("/tmp"), &cfg, "strict", &v, None)
            .unwrap()
            .expect("a profile is configured");
        let state = crate::util::project_state_dir(Path::new("/tmp"));
        let mut i = 0;
        let mut rw_state = false;
        while i + 2 < resolved.args.len() {
            if resolved.args[i] == "--bind" && resolved.args[i + 1] == state.display().to_string() {
                rw_state = true;
            }
            i += 1;
        }
        assert!(!rw_state, "{:?}", resolved.args);
        assert!(resolved
            .args
            .windows(3)
            .any(|w| w[0] == "--ro-bind" && w[1] == state.display().to_string()));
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
        std::fs::write(dir.join("notes.md"), b"# notes\n").unwrap();
        let protected = protect_paths(std::slice::from_ref(&*dir));
        assert!(protected.contains(&dir.join(".git/hooks")), "{protected:?}");
        assert!(
            protected.contains(&dir.join(".git/config")),
            "{protected:?}"
        );
        assert!(protected.contains(&dir.join(".env")), "{protected:?}");
        assert!(!protected.contains(&dir.join("notes.md")), "{protected:?}");
    }

    #[test]
    fn a_worktree_git_file_is_protected() {
        let dir = crate::util::TempRoot::new("worktree");
        crate::util::ensure_dir(&dir).unwrap();
        std::fs::write(dir.join(".git"), b"gitdir: /elsewhere\n").unwrap();
        let protected = protect_paths(std::slice::from_ref(&*dir));
        assert!(protected.contains(&dir.join(".git")), "{protected:?}");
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
            devices: true,
            unshare_user: true,
            unshare_cgroup: true,
            mask_sockets: false,
            protect_repo: false,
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
            args.contains(&format!("--bind {} {}", mine.display(), mine.display())),
            "this project's socket is not bound: {args}"
        );
        assert!(
            !args.contains(&format!("--bind {} {}", sockets.display(), sockets.display())),
            "the whole socket directory was handed to the sandbox: {args}"
        );
        assert!(
            args.contains(&format!("--ro-bind /dev/null {}", foreign.display())),
            "the default server's socket leaks in: {args}"
        );
    }
}
