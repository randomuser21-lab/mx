//! `mx doctor`: the environment probe. Reports the project, config, memory,
//! tmux, every enabled harness (binary, login, MCP wiring, codex flags),
//! and the worker/session counts. Only doctor's own problems fail the command.

use crate::config::Config;
use crate::registry;
use crate::socket_for;
use crate::tmux::Tmux;
use crate::util::{self, project_config_path, project_state_dir, which};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
/// `MemAvailable` from `/proc/meminfo`, in MiB. This is the number a
/// `--memory-budget` has to be set against, and the one thing mx cannot infer
/// from a worker record.
fn available_memory_mib() -> Option<u64> {
    let text = std::fs::read_to_string("/proc/meminfo").ok()?;
    let line = text.lines().find(|l| l.starts_with("MemAvailable:"))?;
    let kb: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kb / 1024)
}

pub(crate) fn cmd_doctor(root: &Path, socket_arg: Option<String>) -> Result<i32, String> {
    let mut problems = 0;
    println!(
        "project     {}",
        util::display_safe(&root.display().to_string(), false)
    );
    println!(
        "config      {}",
        util::display_safe(&project_config_path(root).display().to_string(), false)
    );
    // The one number `--memory-budget` needs and mx cannot know on its own:
    // the budget is declared per worker, so the operator has to see what the
    // host actually has to set it against.
    match available_memory_mib() {
        Some(mib) => println!("memory      MemAvailable {mib} MiB"),
        None => println!("memory      MemAvailable unknown (/proc/meminfo unreadable)"),
    }
    let cfg = match Config::load(root) {
        Ok(cfg) => cfg,
        Err(e) => {
            println!("config      invalid: {}", util::display_safe(&e, false));
            return Err(format!(
                "configuration error: {}",
                util::display_safe(&e, false)
            ));
        }
    };
    let tmux = Tmux::new(&socket_for(&cfg, root, socket_arg));
    if tmux.available() {
        println!(
            "tmux        ok{}",
            if tmux.socket.is_empty() {
                String::new()
            } else {
                format!(" (socket {})", util::display_safe(&tmux.socket, false))
            }
        );
        // `paste-buffer -p` (bracketed paste) and `#{window_activity}` predate
        // 2.4; an older server still runs but mis-delivers multiline input and
        // reports no activity. Warn, never fail: the operator may be pinned.
        if let Some((major, minor)) = tmux.version() {
            if (major, minor) < (2, 4) {
                println!(
                    "warning     tmux        version {major}.{minor} is older than 2.4: paste-buffer -p and window_activity may misbehave"
                );
            }
        }
    } else {
        println!("tmux        missing");
        problems += 1;
    }
    // `which` walks PATH with one `stat` per directory, and doctor asks for
    // every enabled harness in one pass. Memoize the answer
    // per binary: the same diagnostics, one PATH walk per distinct command.
    let mut which_cache: HashMap<String, Option<PathBuf>> = HashMap::new();
    let mut which_cached = |bin: &str| {
        which_cache
            .entry(bin.to_string())
            .or_insert_with(|| which(bin))
            .clone()
    };
    for h in cfg.enabled_harnesses() {
        // The binary spawn would run: the whole command, placeholder-expanded
        // with the spawn's machine Vars (`{home}`/`{uid}`/`{runtime}`/`{root}`),
        // as one executable — a spaced path, a `{home}` path and embedded args
        // are each a single name here, exactly as `build_command` quotes them.
        let bin = crate::worker::harness_binary(h, root).unwrap_or_default();
        let required = h.name == cfg.general.default_harness;
        let installed = which_cached(&bin).is_some();
        if let Some(path) = which_cached(&bin) { println!(
            "harness     {:<8} ok  {}",
            util::display_safe(&h.name, false),
            util::display_safe(&path.display().to_string(), false)
        ); } else {
            println!(
                "harness     {:<8} missing  {} (not installed{})",
                util::display_safe(&h.name, false),
                util::display_safe(&h.command, false),
                if required { ", default harness" } else { "" }
            );
            if required {
                problems += 1;
            }
        }
        // A harness that is installed but signed out starts a worker that can
        // only ask the user to log in. Report the missing credential file, and
        // never fail doctor for it: the binary is what the launch needs.
        if let Some(check) = crate::harness::from_name(&h.name).login_check() {
            if check.path.is_file() {
                println!("login       {:<8} ok", util::display_safe(&h.name, false));
            } else {
                println!(
                    "login       {:<8} signed out  {}",
                    util::display_safe(&h.name, false),
                    check.hint
                );
            }
        }
        // MCP wiring: an unwired server is invisible everywhere else, and a
        // missing one is the difference between "mx tools work" and "the agent
        // has no tools". Never fails doctor: lazy wiring is legal, and the
        // harness row above already owns the only failure (missing default).
        // An absent binary prints the same `missing (skipped)` as
        // Keep the mcp diagnostic in step with `mx mcp install`, so the two agree.
        if installed {
            let kind = crate::harness::from_name(&h.name);
            match kind.wiring_paths(root) {
                Some((scope, paths)) => {
                    // Any accepted location counts as wired (OpenCode has
                    // two, HA-02); the first existing one is shown, else
                    // the install target doctor used to name.
                    let shown = paths
                        .iter()
                        .find(|path| path.is_file())
                        .cloned()
                        .unwrap_or_else(|| paths[0].clone());
                    let status = if shown.is_file() { "ok" } else { "unwired" };
                    println!(
                        "mcp         {:<8} {:<7} {} {}",
                        util::display_safe(&h.name, false),
                        status,
                        scope,
                        util::display_safe(&shown.display().to_string(), false),
                    );
                    // HA-03: the Codex wiring file is global and shared,
                    // so an mx binary that has since moved stays wrong
                    // for every session on the machine while this line
                    // still says ok. Warn (never fail: a deliberate pin
                    // is the operator's call), naming the remedy.
                    if kind.is_codex() {
                        if let Some(detail) =
                            crate::harness::builtins::codex::stale_codex_mx_binary()
                        {
                            println!(
                                "warning     codex    stale mx binary in {}: {}; rerun `mx install codex`",
                                util::display_safe(&shown.display().to_string(), false),
                                util::display_safe(&detail, false),
                            );
                        }
                    }
                }
                None => println!(
                    "mcp         {:<8} n/a     (per-worker/launch-arg wiring)",
                    util::display_safe(&h.name, false),
                ),
            }
        } else {
            println!(
                "mcp         {:<8} missing (skipped)",
                util::display_safe(&h.name, false)
            );
        }
        // Codex stalls on its first shell command when it is launched with an
        // interactive approval policy, and the stall looks like a busy worker.
        // `--no-alt-screen` keeps the scrollback that `capture` and `read`
        // inspect. Warn instead of failing: a user may have a deliberate setup.
        // Aliases such as `codex-fast` are the same UI, so match the kind.
        if !crate::harness::from_name(&h.name).is_codex() {
            continue;
        }
        // Only `never` runs unattended. `on-request` is exactly the setting
        // that leaves a worker waiting on a prompt, so it must not pass.
        let unattended = h.args.iter().any(|a| a == "--approve-for-me")
            || h.args
                .windows(2)
                .any(|w| matches!(w[0].as_str(), "-a" | "--ask-for-approval") && w[1] == "never");
        if !unattended {
            println!(
                "warning     codex    no approval flag: workers will wait on a prompt (add args = [\"-a\", \"never\"])"
            );
        }
        if !h.args.iter().any(|a| a == "--no-alt-screen") {
            println!(
                "warning     codex    no --no-alt-screen: capture only sees the visible screen"
            );
        }
    }
    let state = project_state_dir(root);
    println!(
        "state       {}",
        util::display_safe(&state.display().to_string(), false)
    );
    let workers = registry::list(root)?;
    // One snapshot instead of one subprocess per worker.
    let live_sessions: std::collections::HashSet<String> = tmux.sessions().into_iter().collect();
    let live = workers
        .iter()
        .filter(|a| live_sessions.contains(&*a.session))
        .count();
    println!("workers      {} tracked, {} live", workers.len(), live);
    if !cfg.general.status_hint {
        println!("hint        status hint disabled");
    }
    if problems > 0 {
        return Err(format!("{problems} problem(s) found"));
    }
    println!("\nEverything is ready.");
    Ok(0)
}
