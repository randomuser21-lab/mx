//! The dashboard panel cache and runner.
//!
//! A panel is a plugin whose `command` prints a few lines the dashboard draws.
//! [`PanelCache`] runs each enabled panel only when its `interval` elapsed;
//! [`run_panel`] runs one panel under a hard timeout and byte/line caps, and
//! never lets a chatty or hanging child wedge the tick.

use crate::util;
use std::collections::VecDeque;
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use super::{Kind, Plugin, Registry};

/// Cap on the lines one panel keeps: a panel is a glance, not a log.
const PANEL_MAX_LINES: usize = 64;
/// Cap on the bytes one panel read touches, stdout and stderr alike.
const PANEL_MAX_BYTES: u64 = 8 << 10;
/// How long one panel may run before it is killed.
const PANEL_TIMEOUT: Duration = Duration::from_secs(5);
/// How often a panel that is still running is polled.
const PANEL_POLL: Duration = Duration::from_millis(10);
/// How long a reader thread gets to hand over what it read once the child is
/// gone. Bounded, because a grandchild holding the pipe must not hold the tick.
const PANEL_READ_GRACE: Duration = Duration::from_millis(100);

/// One panel's latest output, ready to draw.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PanelData {
    /// Plugin name, so two panels never blur together.
    pub name: String,
    /// What the panel is called on screen: the manifest description, or the
    /// name when the manifest carries none.
    pub title: String,
    /// The panel's own lines, sanitized and clipped.
    pub lines: Vec<String>,
    /// Why the panel has nothing to show, when it failed.
    pub error: Option<String>,
}

/// Cached panel output: one entry per enabled panel plugin, plus the instant
/// each was last run.
///
/// The cache is what makes a panel cheap: the dashboard asks for a refresh
/// every tick, and only a plugin whose `interval` has elapsed is run again.
#[derive(Debug, Default)]
pub struct PanelCache {
    data: Vec<PanelData>,
    last: VecDeque<(String, Instant)>,
}

impl PanelCache {
    /// The panels to draw, in load order.
    pub fn data(&self) -> &[PanelData] {
        &self.data
    }

    /// Run every enabled panel whose interval elapsed, keep the others.
    ///
    /// A plugin that vanished from the registry loses its entry. A plugin that
    /// fails keeps an empty `lines` and a filled `error`, so a broken panel is
    /// visible instead of fatal. An idle tick allocates nothing: the registry
    /// is walked through [`Registry::of_kind`], never copied.
    pub fn refresh(&mut self, root: &Path, plugins: &Registry) {
        let now = Instant::now();
        // One pass over the registry, not one per retain/loop: a panel-heavy
        // registry used to re-filter the whole plugin list three times a tick.
        let panels: Vec<&Plugin> = plugins.of_kind(Kind::Panel).collect();
        self.data.retain(|data| panels.iter().any(|p| p.name == data.name));
        self.last.retain(|(name, _)| panels.iter().any(|p| p.name == *name));
        for plugin in panels {
            let due = match self.last.iter().find(|(name, _)| *name == plugin.name) {
                Some((_, at)) => now.duration_since(*at).as_secs() >= plugin.interval,
                None => true,
            };
            if !due {
                continue;
            }
            let data = run_panel(root, plugin);
            // Stamp after the run: a panel that took 5 s to time out would
            // otherwise be immediately due again with the pre-run `now`.
            let stamped = Instant::now();
            match self.data.iter_mut().find(|data| data.name == plugin.name) {
                Some(slot) => *slot = data,
                None => self.data.push(data),
            }
            match self.last.iter_mut().find(|(name, _)| *name == plugin.name) {
                Some(slot) => slot.1 = stamped,
                None => self.last.push_back((plugin.name.clone(), stamped)),
            }
        }
    }
}

/// Run one panel plugin once and read what it printed.
///
/// stdout is capped at [`PANEL_MAX_BYTES`] and [`PANEL_MAX_LINES`] lines, and
/// stdout and stderr are each drained on their own thread so a chatty plugin
/// cannot fill a pipe and wedge the read. The whole run is bounded by
/// [`PANEL_TIMEOUT`]: a panel that outlives it is killed and reaped. The panel
/// runs in its own process group, and the group is killed if a reader is still
/// blocked once the child is gone, so a grandchild that inherited the pipe and
/// never closed it dies too: the pipe closes, the reader reaches EOF and ends,
/// and no thread is left blocked in `read_to_end` after the run. Every failure
/// path returns a `PanelData` with an `error`: a panel that cannot run is drawn
/// as a problem, never as a panic.
fn run_panel(root: &Path, plugin: &Plugin) -> PanelData {
    let mut data = PanelData {
        name: plugin.name.clone(),
        title: if plugin.description.trim().is_empty() {
            plugin.name.clone()
        } else {
            plugin.description.clone()
        },
        lines: Vec::new(),
        error: None,
    };
    let mut command = Command::new(&plugin.command[0]);
    command
        .args(&plugin.command[1..])
        .current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // Put the panel in its own process group so the whole group can be killed
    // after the child exits, reaping any grandchild that inherited the pipe.
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(e) => {
            data.error = Some(format!(
                "{}: {}",
                util::display_safe(&plugin.command[0], false),
                e
            ));
            return data;
        }
    };
    let pid = child.id();
    let (stx, srx) = std::sync::mpsc::channel();
    if let Some(err) = child.stderr.take() {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = err.take(PANEL_MAX_BYTES).read_to_end(&mut buf);
            let _ = stx.send(buf);
        });
    }
    // stdout is read on a thread of its own, and neither reader is ever
    // joined: a panel that hangs, or a grandchild that inherited the pipe,
    // must not be able to wedge the dashboard tick. Each reader sends what it
    // read once its pipe closes; the receives below are bounded, and a group
    // whose pipe is still held is killed so the reader can reach EOF.
    let (tx, rx) = std::sync::mpsc::channel();
    if let Some(stdout) = child.stdout.take() {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = stdout.take(PANEL_MAX_BYTES).read_to_end(&mut buf);
            let _ = tx.send(buf);
        });
    }
    let deadline = Instant::now() + PANEL_TIMEOUT;
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(PANEL_POLL),
            Ok(None) => {
                // The panel never returned: kill its whole group (so no
                // grandchild is left holding the pipe), then reap it, so no
                // zombie is left behind.
                timed_out = true;
                kill_process_group(pid);
                let _ = child.kill();
                break child.wait();
            }
            Err(e) => break Err(e),
        }
    };
    // The child is gone (exited, or killed and reaped above). A reader sends
    // what it read once its pipe closes; a grandchild that inherited the pipe
    // and never closed it keeps that reader blocked, so kill the group to
    // close it. Bounded throughout, so a survivor can never hold the tick.
    let mut out = rx.recv_timeout(PANEL_READ_GRACE).ok();
    let mut stderr = srx.recv_timeout(PANEL_READ_GRACE).ok();
    if out.is_none() || stderr.is_none() {
        kill_process_group(pid);
        if out.is_none() {
            out = rx.recv_timeout(PANEL_READ_GRACE).ok();
        }
        if stderr.is_none() {
            stderr = srx.recv_timeout(PANEL_READ_GRACE).ok();
        }
    }
    let out = out.unwrap_or_default();
    let stderr = stderr.unwrap_or_default();
    data.lines = String::from_utf8_lossy(&out)
        .lines()
        .take(PANEL_MAX_LINES)
        .map(|line| util::display_safe(line.trim_end(), false))
        .collect();
    while data.lines.last().is_some_and(|line| line.is_empty()) {
        data.lines.pop();
    }
    if timed_out {
        data.error = Some("timed out".to_string());
    } else {
        match status {
            Ok(status) if status.success() => {}
            Ok(status) => {
                data.error = Some(match status.code() {
                    Some(code) => format!("exit {code}"),
                    None => "killed by a signal".to_string(),
                });
            }
            Err(e) => data.error = Some(format!("wait: {e}")),
        }
    }
    if data.error.is_none() {
        // stderr is a note, not a verdict: a panel that prints valid lines and
        // a warning must still show its lines. Only a panel with nothing on
        // stdout is an error.
        let stderr = String::from_utf8_lossy(&stderr);
        let stderr = stderr.trim();
        if !stderr.is_empty() && data.lines.is_empty() {
            data.error = Some(util::display_safe(stderr, false));
        }
    }
    data
}

/// Kill the process group led by `pid`, so no grandchild survives the panel.
///
/// Best effort and libc-free: the child was started with `process_group(0)`, so
/// its group id is its pid and `kill -KILL -<pid>` targets the whole group. A
/// missing `kill` binary or an already-gone group is ignored; the bounded
/// receives in `run_panel` mean a survivor can never hang the tick.
#[cfg(unix)]
fn kill_process_group(pid: u32) {
    let _ = Command::new("kill")
        .arg("-KILL")
        .arg(format!("-{pid}"))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

#[cfg(not(unix))]
fn kill_process_group(_pid: u32) {}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// A panel plugin with `argv` as its command, for `run_panel`.
    fn panel(root: &Path, argv: &[&str]) -> Plugin {
        Plugin {
            name: "panel-test".into(),
            kind: Kind::Panel,
            description: "a panel".into(),
            command: argv.iter().map(|s| s.to_string()).collect(),
            requires: Vec::new(),
            enabled: true,
            mcp: None,
            schema_version: super::super::SCHEMA_VERSION,
            engines: None,
            interval: 1,
            hooks: super::super::Hooks::default(),
            path: root.join("plugin.toml"),
            origin: super::super::Origin::Project,
        }
    }

    #[test]
    fn run_panel_collects_stdout_lines() {
        let root = util::TempRoot::new("panel-lines");
        let data = run_panel(root.path(), &panel(root.path(), &["printf", "one\\ntwo\\n"]));
        assert!(data.error.is_none(), "{:?}", data.error);
        assert_eq!(data.lines, vec!["one", "two"]);
    }

    #[test]
    fn run_panel_caps_lines_at_the_limit() {
        let root = util::TempRoot::new("panel-cap");
        // 100 numbered lines; only PANEL_MAX_LINES survive.
        let body = "for i in $(seq 1 100); do echo \"$i\"; done";
        let data = run_panel(root.path(), &panel(root.path(), &["sh", "-c", body]));
        assert!(data.error.is_none(), "{:?}", data.error);
        assert_eq!(data.lines.len(), PANEL_MAX_LINES);
    }

    #[test]
    fn run_panel_reports_a_non_zero_exit() {
        let root = util::TempRoot::new("panel-exit");
        let data = run_panel(root.path(), &panel(root.path(), &["sh", "-c", "exit 3"]));
        assert_eq!(data.error.as_deref(), Some("exit 3"));
    }

    #[test]
    fn run_panel_kills_a_panel_that_outlives_the_timeout() {
        let root = util::TempRoot::new("panel-timeout");
        // Sleeps past PANEL_TIMEOUT; the panel must be killed, not hang.
        let data = run_panel(root.path(), &panel(root.path(), &["sleep", "30"]));
        assert_eq!(data.error.as_deref(), Some("timed out"));
    }

    #[test]
    fn run_panel_does_not_hang_when_a_grandchild_holds_the_pipe() {
        let root = util::TempRoot::new("panel-grandchild");
        // The shell exits at once but leaves a grandchild holding stdout open:
        // the old reader threads blocked in read_to_end and leaked one thread
        // per refresh. The panel must return promptly, with the line it printed.
        let start = Instant::now();
        let data = run_panel(
            root.path(),
            &panel(root.path(), &["sh", "-c", "sleep 5 & echo hi; exit 0"]),
        );
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "run_panel hung on a grandchild-held pipe"
        );
        assert!(data.error.is_none(), "{:?}", data.error);
        assert_eq!(data.lines, vec!["hi"]);
    }

    /// A panel plugin with a custom name, interval and argv, for `refresh`.
    fn panel_cfg(root: &Path, name: &str, interval: u64, argv: &[&str]) -> Plugin {
        Plugin {
            name: name.into(),
            kind: Kind::Panel,
            description: "a panel".into(),
            command: argv.iter().map(|s| s.to_string()).collect(),
            requires: Vec::new(),
            enabled: true,
            mcp: None,
            schema_version: super::super::SCHEMA_VERSION,
            engines: None,
            interval,
            hooks: super::super::Hooks::default(),
            path: root.join("plugin.toml"),
            origin: super::super::Origin::Project,
        }
    }

    /// A registry holding exactly `plugins`, no warnings.
    fn registry_of(plugins: Vec<Plugin>) -> Registry {
        Registry {
            plugins,
            warnings: Vec::new(),
            invalid: Vec::new(),
        }
    }

    #[test]
    fn refresh_skips_a_panel_whose_interval_has_not_elapsed() {
        let root = util::TempRoot::new("panel-gating");
        // The panel appends one line per run, so the file counts its runs.
        let counter = root.path().join("runs");
        let script = format!("echo x >> {}", counter.display());
        let plugin = panel_cfg(root.path(), "gate", 5, &["sh", "-c", script.as_str()]);
        let reg = registry_of(vec![plugin]);
        let mut cache = PanelCache::default();

        // First tick: `last` has no entry, so the panel is due and runs once.
        cache.refresh(root.path(), &reg);
        assert_eq!(cache.data().len(), 1, "first refresh must run the panel");
        assert_eq!(fs::read_to_string(&counter).unwrap().lines().count(), 1);

        // The 5 s interval has not elapsed: no relaunch, but the cached entry
        // must survive the idle tick.
        cache.refresh(root.path(), &reg);
        assert_eq!(cache.data().len(), 1, "an idle tick must keep the cached panel");
        assert_eq!(
            fs::read_to_string(&counter).unwrap().lines().count(),
            1,
            "a panel was re-run before its interval elapsed"
        );
    }

    #[test]
    fn refresh_drops_a_panel_that_vanished_from_the_registry() {
        let root = util::TempRoot::new("panel-vanish");
        let plugin = panel_cfg(root.path(), "gone", 5, &["true"]);
        let mut cache = PanelCache::default();

        cache.refresh(root.path(), &registry_of(vec![plugin]));
        assert_eq!(cache.data().len(), 1, "the panel must be cached after the first refresh");

        // The plugin is gone from the registry: its cached entry must be dropped,
        // never leaked.
        cache.refresh(root.path(), &registry_of(Vec::new()));
        assert!(
            cache.data().is_empty(),
            "a vanished panel leaked its cache entry: {:?}",
            cache.data()
        );
    }
}