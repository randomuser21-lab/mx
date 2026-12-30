//! `mx doctor`: the environment probe. Reports the project, config, memory,
//! tmux, every enabled harness (binary, login, codex flags),
//! and the worker/session counts. Only doctor's own problems fail the command.

use crate::config::socket_for;
use crate::config::{Config, Harness};
use crate::registry;
use crate::tmux::Tmux;
use crate::util::{self, project_config_path, project_state_dir, which};
use std::collections::{HashMap, HashSet};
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

/// The value of every occurrence of a Codex option, in each form its parser
/// accepts: `-a never`, `-anever`, `-a=never`, `--ask-for-approval=never`.
fn codex_option_values<'a>(args: &'a [String], short: &str, long: &str) -> Vec<&'a str> {
    let mut out = Vec::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if arg == short || arg == long {
            out.extend(args.next().map(String::as_str));
        } else if let Some(value) = arg.strip_prefix(long).and_then(|v| v.strip_prefix('=')) {
            out.push(value);
        } else if let Some(value) = arg.strip_prefix(short).filter(|_| !arg.starts_with("--")) {
            out.push(value.strip_prefix('=').unwrap_or(value));
        }
    }
    out
}

/// Whether the args set Codex's config `key` to `value` (`-c key="value"`).
fn codex_config_is(args: &[String], key: &str, value: &str) -> bool {
    codex_option_values(args, "-c", "--config")
        .iter()
        .filter_map(|pair| pair.split_once('='))
        .any(|(k, v)| k.trim() == key && v.trim().trim_matches(['"', '\'']) == value)
}

/// Whether these args keep Codex from ever asking for an approval. Only `never`
/// does: `on-request` is exactly the setting that leaves a worker waiting on a
/// prompt, so it must not pass.
fn codex_runs_unattended(args: &[String]) -> bool {
    args.iter().any(|a| {
        matches!(
            a.as_str(),
            "--approve-for-me" | "--dangerously-bypass-approvals-and-sandbox" | "--yolo"
        )
    }) || codex_option_values(args, "-a", "--ask-for-approval").contains(&"never")
        || codex_config_is(args, "approval_policy", "never")
}

/// The `mx install` spelling that writes `harness`'s instructions file. The
/// command refuses a harness mx does not ship; the bare form writes the file
/// those read.
fn install_command(harness: &str) -> String {
    if crate::harness::instructions_file(Some(harness)).is_ok() {
        format!("mx install {}", util::display_safe(harness, false))
    } else {
        "mx install".to_string()
    }
}

/// How many of these workers have a live session.
///
/// One snapshot per recorded server, not one subprocess per worker: a worker
/// lives on the socket its record names, whatever this process resolved.
fn live_count(workers: &[registry::Worker]) -> usize {
    let mut live_sessions: HashMap<&str, HashSet<String>> = HashMap::new();
    workers
        .iter()
        .filter(|a| {
            let socket = crate::worker::socket_ref(a);
            live_sessions
                .entry(socket)
                .or_insert_with(|| Tmux::new(socket).sessions().into_iter().collect())
                .contains(&*a.session)
        })
        .count()
}

/// Report on tmux. Returns the number of problems.
fn check_tmux(tmux: &Tmux) -> usize {
    if tmux.available() {
        println!(
            "tmux        ok{}",
            if tmux.socket.is_empty() {
                String::new()
            } else {
                format!(" (socket {})", util::display_safe(&tmux.socket, false))
            }
        );
        // The newest thing a launch cannot do without is `respawn-pane -c`,
        // which tmux has since 2.6.
        if let Some((major, minor)) = tmux.version() {
            if (major, minor) < (2, 6) {
                println!(
                    "warning     tmux        version {major}.{minor} is older than 2.6: workers cannot start (respawn-pane has no -c)"
                );
            }
        }
        0
    } else {
        println!("tmux        missing  install tmux 2.6 or later and put it in PATH");
        1
    }
}

/// Report on one enabled harness: its binary, its login and, for Codex, the
/// flags a worker needs. Returns the number of problems.
fn check_harness(
    root: &Path,
    cfg: &Config,
    h: &Harness,
    which: &mut impl FnMut(&str) -> Option<PathBuf>,
) -> usize {
    // The binary spawn would run: the whole command, placeholder-expanded
    // with the spawn's machine Vars (`{home}`/`{uid}`/`{runtime}`/`{root}`),
    // as one executable — a spaced path, a `{home}` path and embedded args
    // are each a single name here, exactly as `build_command` quotes them.
    let bin = crate::worker::harness_binary(h, root).unwrap_or_default();
    let required = h.name == cfg.general.default_harness;
    if let Some(why) = h.unusable() {
        println!(
            "harness     {:<8} broken  {why}{}",
            util::display_safe(&h.name, false),
            if required { ", default harness" } else { "" }
        );
        return usize::from(required);
    }
    let mut problems = 0;
    if let Some(path) = which(&bin) {
        println!(
            "harness     {:<8} ok  {}",
            util::display_safe(&h.name, false),
            util::display_safe(&path.display().to_string(), false)
        );
    } else {
        println!(
            "harness     {:<8} missing  {} (not installed{})",
            util::display_safe(&h.name, false),
            util::display_safe(&h.command, false),
            if required { ", default harness" } else { "" }
        );
        if required {
            println!(
                "            install it, or set `default_harness` under [general] to one that is installed"
            );
            problems = 1;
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
    // Codex stalls on its first shell command when it is launched with an
    // interactive approval policy, and the stall looks like a busy worker.
    // `--no-alt-screen` keeps the scrollback that `capture` and `read`
    // inspect. Warn instead of failing: a user may have a deliberate setup.
    // Aliases such as `codex-fast` are the same UI, so match the kind.
    if !crate::harness::from_name(&h.name).is_codex() {
        return problems;
    }
    if !codex_runs_unattended(&h.args) {
        println!(
            "warning     codex    no approval flag: workers will wait on a prompt (add args = [\"-a\", \"never\"])"
        );
    }
    if !h.args.iter().any(|a| a == "--no-alt-screen")
        && !codex_config_is(&h.args, "tui.alternate_screen", "never")
    {
        println!("warning     codex    no --no-alt-screen: capture only sees the visible screen");
    }
    problems
}

/// Nobody runs mx in a folder that is gone, so its workers would never show.
fn warn_vanished_projects() {
    for gone in util::vanished_projects() {
        let live = registry::list(&gone).map_or(0, |workers| live_count(&workers));
        if live > 0 {
            let gone = util::display_safe(&gone.display().to_string(), false);
            println!(
                "warning     project   {gone} no longer exists but {live} of its worker(s) still run; see `mx --root {} worker list`",
                util::shell_quote(&gone)
            );
        }
    }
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
    // Read by an older mx, and still a mark of the project root.
    let old_config = root.join(".mx/config.toml");
    if old_config.is_file() {
        println!(
            "warning     config      {} is not read; the project config is the file above",
            util::display_safe(&old_config.display().to_string(), false)
        );
    }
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
            return Err(format!(
                "configuration error: {}",
                util::display_safe(&e, false)
            ));
        }
    };
    let tmux = Tmux::new(&socket_for(&cfg, root, socket_arg));
    problems += check_tmux(&tmux);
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
        problems += check_harness(root, &cfg, h, &mut which_cached);
    }
    // The block `mx install` writes is what a worker reads when its harness has
    // no argv brief channel (OMP) and the rule a user edits on disk. A project
    // that never installed still works, so this is a warning with the exact
    // command that fixes it, not a failure.
    if !crate::config::instructions::has_instructions_block(root, &cfg.general.default_harness) {
        println!(
            "warning     install   no <!-- mx:begin --> block for the default harness; run `{}`",
            install_command(&cfg.general.default_harness)
        );
    }
    let state = project_state_dir(root);
    println!(
        "state       {}",
        util::display_safe(&state.display().to_string(), false)
    );
    let workers = registry::list(root)?;
    println!(
        "workers      {} tracked, {} live",
        workers.len(),
        live_count(&workers)
    );
    warn_vanished_projects();
    if !cfg.general.status_hint {
        println!("hint        status hint disabled");
    }
    if problems > 0 {
        return Err(format!("{problems} problem(s) found"));
    }
    println!("\nEverything is ready.");
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_unattended_codex_spelling_is_recognised() {
        let args =
            |list: &[&str]| -> Vec<String> { list.iter().map(ToString::to_string).collect() };
        for ok in [
            &["-a", "never"][..],
            &["-anever"],
            &["--ask-for-approval=never"],
            &["-c", "approval_policy=\"never\""],
            &["--config=approval_policy=never"],
            &["--dangerously-bypass-approvals-and-sandbox"],
        ] {
            assert!(codex_runs_unattended(&args(ok)), "{ok:?}");
        }
        for asks in [
            &["-a", "on-request"][..],
            &["--ask-for-approval=on-request"],
            &["-c", "approval_policy=on-request"],
            &["-c", "model=never"],
            &["never"],
            &[],
        ] {
            assert!(!codex_runs_unattended(&args(asks)), "{asks:?}");
        }
    }

    /// The advice must be a command `mx install` accepts.
    #[test]
    fn the_install_advice_never_names_a_custom_harness() {
        assert_eq!(install_command("codex"), "mx install codex");
        assert_eq!(install_command("company"), "mx install");
    }
}
