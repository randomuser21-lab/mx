use crate::config::Config;
use crate::plugin::Plugin;
use crate::util::display_safe;
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
use super::*;

/// The plugin named after a worker's harness, when it declares `hook`.
///
/// A plugin attaches to a worker through the harness name, the same rule the
/// `mcp` and `install` hooks use: a plugin called `omp` is the plugin of every
/// worker launched with the `omp` harness.
pub(crate) fn harness_hook<'a, F>(cfg: &'a Config, harness: &str, declared: F) -> Option<&'a Plugin>
where
    F: Fn(&crate::plugin::Hooks) -> bool,
{
    cfg.plugins
        .get(harness)
        .filter(|p| p.enabled && declared(&p.hooks))
}

/// One `{"schema":1,"hook":NAME,"ctx":{...}}` request line.
pub(crate) fn hook_request(hook: &str, ctx: &crate::harness::HarnessCtx) -> String {
    let mut out = String::with_capacity(192);
    out.push_str("{\"schema\":1,\"hook\":");
    out.push_str(&crate::registry::json_string(hook));
    out.push_str(",\"ctx\":{\"worker\":");
    out.push_str(&crate::registry::json_string(ctx.worker));
    out.push_str(",\"parent\":");
    out.push_str(&crate::registry::json_string(ctx.parent));
    out.push_str(",\"root\":");
    out.push_str(&crate::registry::json_string(&ctx.root.display().to_string()));
    out.push_str(",\"dir\":");
    out.push_str(&crate::registry::json_string(&ctx.dir.display().to_string()));
    out.push_str(",\"socket\":");
    out.push_str(&crate::registry::json_string(ctx.socket));
    out.push_str(",\"session\":");
    out.push_str(&crate::registry::json_string(ctx.session));
    out.push_str(",\"resume\":");
    out.push_str(if ctx.resume { "true" } else { "false" });
    out.push_str(",\"fresh\":");
    out.push_str(if ctx.fresh { "true" } else { "false" });
    out.push_str("}}");
    out
}

/// Cap on the bytes one hook response may occupy.
const HOOK_MAX_LINE: u64 = 64 << 10;
/// How long a hook may take before it is killed.
const HOOK_TIMEOUT: Duration = Duration::from_secs(5);

/// Poll `child` until it exits, the deadline passes, or the wait fails.
///
/// `on_exit` turns the collected exit status into the caller's result. The
/// timeout (kill + reap) and wait-error paths are shared so the two hook
/// runners cannot drift apart.
pub(crate) fn wait_hook<T>(
    child: &mut std::process::Child,
    shown: &str,
    deadline: std::time::Instant,
    on_exit: impl FnOnce(std::process::ExitStatus) -> Result<T, String>,
) -> Result<T, String> {
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return on_exit(status),
            Ok(None) if std::time::Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "hook `{}` did not answer within {}s",
                    shown,
                    HOOK_TIMEOUT.as_secs()
                ));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(e) => return Err(format!("cannot wait for hook `{}`: {}", shown, e)),
        }
    }
}

/// Run a hook argv: one JSON request line on stdin, one JSON line on stdout.
///
/// stdin is closed after the request so a hook that reads to EOF is not left
/// waiting, and stderr is not read because the protocol carries the error. A
/// hook that has not finished within [`HOOK_TIMEOUT`] is killed, so a wedged
/// plugin cannot stall a spawn or a status pass. The exit code comes back with
/// stdout: `hooks.status` is its exit code.
///
/// Shared with `mx doctor`, whose hook gets an empty request line.
pub(crate) fn run_hook_line(
    argv: &[String],
    request: &str,
    cwd: &Path,
) -> Result<(Option<i32>, String), String> {
    use std::io::{BufRead, BufReader, Read, Write};
    let shown = display_safe(&argv[0], false);
    let mut child = std::process::Command::new(&argv[0])
        .args(&argv[1..])
        .current_dir(cwd)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| format!("cannot run hook `{}`: {}", shown, e))?;
    child
        .stdin
        .as_mut()
        .expect("stdin is piped")
        .write_all(request.as_bytes())
        .map_err(|e| {
            // Reap the child so a write error (EPIPE) does not leave a zombie.
            let _ = child.kill();
            let _ = child.wait();
            format!("cannot feed hook `{}`: {}", shown, e)
        })?;
    // Close stdin: a hook that reads until EOF would otherwise wait forever.
    drop(child.stdin.take());
    let stdout = child.stdout.take().expect("stdout is piped");
    // The reader sends the line over a channel so the wait is bounded: a hook
    // that exits while a grandchild holds stdout open would otherwise block
    // `join` forever, past the timeout.
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        let _ = BufReader::new(stdout.take(HOOK_MAX_LINE)).read_line(&mut line);
        let _ = tx.send(line);
    });
    let deadline = std::time::Instant::now() + HOOK_TIMEOUT;
    wait_hook(&mut child, &shown, deadline, |status| {
        // The child is gone; give the reader the rest of the budget to hand
        // over what it read, then move on.
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        let line = rx.recv_timeout(remaining).unwrap_or_default();
        Ok((status.code(), line))
    })
}

/// Run a hook argv with inherited stdio, bounded by [`HOOK_TIMEOUT`].
///
/// The install hook has no stdin/stdout contract: its output is for the user,
/// so stdio is inherited rather than captured. A hook that outlives the
/// timeout is killed and reaped, so a wedged install hook cannot hang
/// `mx install`.
pub(crate) fn run_hook_inherit(argv: &[String], cwd: &Path) -> Result<(), String> {
    let shown = display_safe(&argv[0], false);
    let mut child = std::process::Command::new(&argv[0])
        .args(&argv[1..])
        .current_dir(cwd)
        .spawn()
        .map_err(|e| format!("cannot run hook `{}`: {}", shown, e))?;
    let deadline = std::time::Instant::now() + HOOK_TIMEOUT;
    wait_hook(&mut child, &shown, deadline, |status| {
        if status.success() {
            Ok(())
        } else {
            Err(format!(
                "hook `{}` exited with {}",
                shown,
                status
                    .code()
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| "no code".into())
            ))
        }
    })
}

/// Parse one hook reply line: `{"ok":true,"args":[…]}` yields the args,
/// `{"ok":false,"error":…}` is the plugin refusing, anything else is an error.
///
/// Shared by every hook that answers with an argv (`spawn`, `mcp`) so the two
/// cannot drift apart.
pub(crate) fn parse_hook_args(line: &str, hook: &str, plugin: &str) -> Result<Vec<String>, String> {
    let value = crate::registry::Json::parse(line.trim())
        .map_err(|e| format!("{} hook `{}`: invalid response: {}", hook, plugin, e))?;
    let fields = value
        .as_object()
        .ok_or_else(|| format!("{} hook `{}`: response is not an object", hook, plugin))?;
    let field = |key: &str| fields.iter().find(|(k, _)| k == key).map(|(_, v)| v);
    match field("ok").and_then(|v| v.as_bool()) {
        // A hook that only approves the base wiring may omit `args`: that is an
        // empty addition. A present but malformed `args` is an error.
        Some(true) => match field("args") {
            None => Ok(Vec::new()),
            Some(v) => v.as_array_strings().ok_or_else(|| {
                format!("{} hook `{}`: `args` is not a string array", hook, plugin)
            }),
        },
        Some(false) => Err(field("error")
            .and_then(|v| v.as_str())
            .unwrap_or("the plugin refused")
            .to_string()),
        None => Err(format!("{} hook `{}`: response has no `ok`", hook, plugin)),
    }
}

/// `hooks.spawn`: the argv the harness must be launched with.
///
/// The plugin answers one JSON line; `ok:false` is the plugin refusing the
/// spawn, and any other answer is an error naming the plugin.
pub(crate) fn spawn_hook_args(p: &Plugin, ctx: &crate::harness::HarnessCtx) -> Result<Vec<String>, String> {
    let argv = p.hooks.spawn.as_ref().expect("caller checked for the hook");
    let shown = display_safe(&p.name, false);
    let (code, line) = run_hook_line(argv, &hook_request("spawn", ctx), ctx.root)
        .map_err(|e| format!("spawn hook `{}`: {}", shown, e))?;
    if code != Some(0) {
        return Err(format!(
            "spawn hook `{}` exited with {}",
            shown,
            code.map(|c| c.to_string())
                .unwrap_or_else(|| "no code".into())
        ));
    }
    parse_hook_args(line.trim(), "spawn", &p.name)
}

/// Whether a spawn hook would run for this request. `spawn_hook_args_for`
/// resolves the same harness; `spawn` asks here so the cheap validation can
/// reject a doomed request before the hook's side effects happen.
pub(crate) fn spawn_hook_declared(cfg: &Config, request: &SpawnRequest) -> bool {
    match resolve_harness(cfg, &request.harness, &request.model) {
        Ok(harness) => harness_hook(cfg, &harness.name, |h| h.spawn.is_some()).is_some(),
        Err(_) => false,
    }
}

/// The spawn hook's argv for one request, or `None` when no plugin named after
/// the harness declares `[hooks.spawn]`.
///
/// Called before the registry lock is taken: the hook is an external process
/// and must never run inside the spawn transaction. An unknown harness keeps
/// the error the spawn body raises for it, so the hook stays silent here.
pub(crate) fn spawn_hook_args_for(
    cfg: &Config,
    root: &Path,
    socket: &str,
    request: &SpawnRequest,
) -> Result<Option<Vec<String>>, String> {
    let name = request.name.trim();
    // An invalid name keeps the error the spawn body raises for it.
    if check_name(name).is_err() {
        return Ok(None);
    }
    let Some(harness) = resolve_harness(cfg, &request.harness, &request.model).ok() else {
        return Ok(None);
    };
    let Some(plugin) = harness_hook(cfg, &harness.name, |h| h.spawn.is_some()) else {
        return Ok(None);
    };
    let session = session_name(cfg, &session_slug(name, 36));
    let dir = resolve_working_dir(request.dir.clone().unwrap_or_else(|| root.to_path_buf()))?;
    let parent = request_parent(request, name);
    let policy = crate::policy::ToolPolicy::all();
    let ctx = crate::harness::HarnessCtx {
        worker: name,
        parent: &parent,
        root,
        dir: &dir,
        socket,
        policy: &policy,
        session: &session,
        resume: request.resume,
        fresh: request.fresh,
    };
    spawn_hook_args(plugin, &ctx).map(Some)
}

/// `hooks.status`: the status a plugin reports for one worker.
///
/// The exit code is the status: 0 running, 1 waiting, 2 done, 3 error. Any
/// other code is a load error, so the caller warns and keeps the source it
/// already had.
pub(crate) fn status_hook_status(
    p: &Plugin,
    ctx: &crate::harness::HarnessCtx,
) -> Result<&'static str, String> {
    let argv = p.hooks.status.as_ref().expect("caller checked for the hook");
    let shown = display_safe(&p.name, false);
    let (code, _line) = run_hook_line(argv, &hook_request("status", ctx), ctx.root)
        .map_err(|e| format!("status hook `{}`: {}", shown, e))?;
    match code {
        Some(0) => Ok("running"),
        Some(1) => Ok("waiting"),
        Some(2) => Ok("done"),
        Some(3) => Ok("error"),
        other => Err(format!(
            "status hook `{}` returned {}",
            shown,
            other
                .map(|c| c.to_string())
                .unwrap_or_else(|| "no exit code".into())
        )),
    }
}

/// Warn about a status hook that cannot answer, once per plugin.
///
/// A status pass runs every tick, so a plugin that keeps answering with an
/// unknown code would otherwise write the same line to the log every tick.
/// The table is keyed by plugin alone: one broken plugin must not silence
/// another, and a plugin that alternates messages cannot grow the table past
/// `MAX_TRACKED`.
pub(crate) fn warn_status_hook_once(plugin: &str, message: &str) {
    // How many plugins are remembered.
    const MAX_TRACKED: usize = 16;
    static LAST: OnceLock<Mutex<Vec<String>>> = OnceLock::new();
    let last = LAST.get_or_init(|| Mutex::new(Vec::new()));
    let mut last = last.lock().unwrap_or_else(|e| e.into_inner());
    if last.iter().any(|seen| seen.as_str() == plugin) {
        return;
    }
    // A plugin the table has never seen evicts the oldest entry.
    if last.len() >= MAX_TRACKED {
        last.remove(0);
    }
    last.push(plugin.to_string());
    crate::log::warning("plugin", message);
}
