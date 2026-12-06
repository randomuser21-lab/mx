//! `mx doctor`: the environment probe. Reports the project, config, memory,
//! tmux, every enabled harness (binary, login, MCP wiring, codex flags),
//! plugin doctor hooks, and the worker/session counts. Only doctor's own
//! problems fail the command.

use crate::config::Config;
use crate::log;
use crate::registry;
use crate::socket_for;
use crate::tmux::Tmux;
use crate::util::{self, first_token, project_config_path, project_state_dir, which};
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
        Some(mib) => println!("memory      MemAvailable {} MiB", mib),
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
        let bin = first_token(&h.command);
        let bin = bin.trim().trim_matches('"').trim_matches('\'').to_string();
        let required = h.name == cfg.general.default_harness;
        let installed = which_cached(&bin).is_some();
        match which_cached(&bin) {
            Some(path) => println!(
                "harness     {:<8} ok  {}",
                util::display_safe(&h.name, false),
                util::display_safe(&path.display().to_string(), false)
            ),
            None => {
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
        }
        // A harness that is installed but signed out starts a worker that can
        // only ask the user to log in. Report the missing credential file, and
        // never fail doctor for it: the binary is what the launch needs.
        if let Some(check) = crate::harness::HarnessKind::from_name(&h.name).login_check() {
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
        if !installed {
            println!(
                "mcp         {:<8} missing (skipped)",
                util::display_safe(&h.name, false)
            );
        } else {
            let kind = crate::harness::HarnessKind::from_name(&h.name);
            match crate::mcpconfig::mcp_wiring_path(root, kind) {
                Some((scope, path)) => {
                    let status = if path.is_file() { "ok" } else { "unwired" };
                    println!(
                        "mcp         {:<8} {:<7} {} {}",
                        util::display_safe(&h.name, false),
                        status,
                        scope,
                        util::display_safe(&path.display().to_string(), false),
                    );
                }
                None => println!(
                    "mcp         {:<8} n/a     (per-worker/launch-arg wiring)",
                    util::display_safe(&h.name, false),
                ),
            }
        }
        // Codex stalls on its first shell command when it is launched with an
        // interactive approval policy, and the stall looks like a busy worker.
        // `--no-alt-screen` keeps the scrollback that `capture` and `read`
        // inspect. Warn instead of failing: a user may have a deliberate setup.
        // Aliases such as `codex-fast` are the same UI, so match the kind.
        if !crate::harness::HarnessKind::from_name(&h.name).is_codex() {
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
    // A plugin with a `doctor` hook is asked to check itself. A broken plugin
    // is reported, never fatal: only doctor's own problems fail the command.
    for plugin in cfg
        .plugins
        .plugins
        .iter()
        .filter(|p| p.enabled && p.hooks.doctor.is_some())
    {
        let argv = plugin.hooks.doctor.as_ref().expect("filtered above");
        let name = util::display_safe(&plugin.name, false);
        let shown = util::display_safe(&argv[0], false);
        // The hook is bounded and killed if it does not answer: `mx doctor`
        // must not hang on a wedged plugin.
        let outcome = crate::worker::run_hook_line(argv, "", root);
        let ok = outcome
            .as_ref()
            .map(|(code, _)| *code == Some(0))
            .unwrap_or(false);
        println!("plugin {} {}", name, if ok { "ok" } else { "ko" });
        if !ok {
            let reason = match outcome {
                Ok((code, _)) => format!(
                    "doctor hook `{}` exited with {}",
                    shown,
                    code.map(|c| c.to_string())
                        .unwrap_or_else(|| "no code".into())
                ),
                Err(e) => e,
            };
            log::warning("plugin", &reason);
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
        return Err(format!("{} problem(s) found", problems));
    }
    println!("\nEverything is ready.");
    Ok(0)
}
