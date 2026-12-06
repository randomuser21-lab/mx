//! Spawning the Prime CLI with a hard timeout and helpers that never hang the
//! dashboard.

use std::io::Read;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::config::Harness;

const CLI_TIMEOUT: Duration = Duration::from_secs(2);
/// How often a running child is reaped while waiting for it to exit. The old
/// 20 ms granularity added up to 20 ms of latency to every roster command that
/// finishes just after a poll; 2 ms keeps the dashboard responsive without a
/// busy spin (the loop sleeps only while the child is still running).
const POLL_INTERVAL: Duration = Duration::from_millis(2);
const STOP_TIMEOUT: Duration = Duration::from_secs(10);
/// Upper bound on the best-effort stderr read after a timeout kill. The group
/// kill closes the pipe in the common case, so this only matters for a helper
/// that escaped the group (setsid); it must stay short so the refresh thread
/// is never held past the deadline.
const STDERR_JOIN_BUDGET: Duration = Duration::from_millis(200);

/// Stop the resident worker hosting a saved session. The daemon and its other
/// sessions are shared with the user, so mx never calls the global `shutdown`.
pub fn stop(harness: &Harness, active_session_id: &str) -> Result<(), String> {
    let output = run_child(
        command_for(harness, &["stop", active_session_id]),
        STOP_TIMEOUT,
    )?;
    if output.status.success() {
        return Ok(());
    }
    Err(format!(
        "prime-agent stop {} failed: {}",
        crate::util::display_safe(active_session_id, false),
        crate::util::display_safe(&output_message(&output), false)
    ))
}

struct ChildOutput {
    status: std::process::ExitStatus,
    stdout: String,
    stderr: String,
}

fn output_message(output: &ChildOutput) -> String {
    let stderr = output.stderr.trim();
    if !stderr.is_empty() {
        return stderr.to_string();
    }
    let stdout = output.stdout.trim();
    if !stdout.is_empty() {
        return stdout.to_string();
    }
    format!("exit status {}", output.status)
}

fn command_for(harness: &Harness, args: &[&str]) -> Command {
    let binary = harness.command.trim().trim_matches('"').trim_matches('\'');
    let mut command = Command::new(binary);
    // Run the CLI in its own process group so a timeout can kill helpers it
    // spawned (a resident daemon, a helper) that inherited our stdout/stderr.
    // A bare child.kill() leaves those holding the pipe open, so the reader
    // threads never reach EOF and join() below hangs the refresh thread.
    command.process_group(0);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

pub(crate) fn run_json(harness: &Harness, args: &[&str]) -> Result<String, String> {
    let output = run_child(command_for(harness, args), CLI_TIMEOUT)?;
    if !output.status.success() {
        return Err(output_message(&output));
    }
    Ok(output.stdout)
}

/// `std::process::Command::output` has no timeout. A stuck TUI/daemon client
/// must not freeze the dashboard, so poll the child and kill it at the deadline.
fn run_child(mut command: Command, timeout: Duration) -> Result<ChildOutput, String> {
    let mut child = command
        .spawn()
        .map_err(|e| format!("cannot run Prime Agent CLI: {}", e))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "cannot read Prime Agent stdout".to_string())?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| "cannot read Prime Agent stderr".to_string())?;
    // Readers write into a shared buffer, not a thread-local one: a join that
    // times out abandons the thread but must not lose the bytes already read.
    let stdout_buf = Arc::new(Mutex::new(Vec::new()));
    let stderr_buf = Arc::new(Mutex::new(Vec::new()));
    let stdout_reader = {
        let buf = Arc::clone(&stdout_buf);
        std::thread::spawn(move || read_all(stdout, buf))
    };
    let stderr_reader = {
        let buf = Arc::clone(&stderr_buf);
        std::thread::spawn(move || read_all(stderr, buf))
    };
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(POLL_INTERVAL);
            }
            Ok(None) => {
                // Kill the whole group, not just the direct child: a helper
                // that inherited our stdout/stderr would otherwise keep the
                // pipe open, so the readers never see EOF and the join below
                // blocks forever (the refresh-thread hang). The group kill
                // closes those write ends; the bounded reads below can never
                // outlive the deadline.
                kill_process_group(child.id());
                let _status = child
                    .wait()
                    .map_err(|e| format!("cannot wait for Prime Agent CLI: {}", e))?;
                let _ = join_within(stderr_reader, STDERR_JOIN_BUDGET);
                drop(stdout_reader);
                let stderr = take_buffer(&stderr_buf);
                return Err(format!(
                    "Prime Agent CLI timed out after {}s{}",
                    timeout.as_secs(),
                    if stderr.trim().is_empty() {
                        String::new()
                    } else {
                        format!(": {}", crate::util::display_safe(stderr.trim(), false))
                    }
                ));
            }
            Err(e) => return Err(format!("cannot poll Prime Agent CLI: {}", e)),
        }
    };
    // The child exited on its own, but a helper it spawned (a detached daemon,
    // a subagent) may still hold the pipe open. An unbounded join here would
    // hang the refresh thread until that helper exits — the same hang the
    // timeout path kills the group to avoid — so bound both joins and read
    // whatever reached the shared buffers. The group is left alive: the
    // resident daemon must survive the CLI that spawned it.
    let _ = join_within(stdout_reader, STDERR_JOIN_BUDGET);
    let _ = join_within(stderr_reader, STDERR_JOIN_BUDGET);
    Ok(ChildOutput {
        status,
        stdout: take_buffer(&stdout_buf),
        stderr: take_buffer(&stderr_buf),
    })
}

fn take_buffer(buf: &Mutex<Vec<u8>>) -> String {
    let bytes = std::mem::take(&mut *buf.lock().unwrap_or_else(|e| e.into_inner()));
    String::from_utf8_lossy(&bytes).to_string()
}

fn read_all(mut reader: impl Read, buf: Arc<Mutex<Vec<u8>>>) {
    let mut chunk = [0u8; 8192];
    loop {
        match reader.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if let Ok(mut guard) = buf.lock() {
                    guard.extend_from_slice(&chunk[..n]);
                }
            }
        }
    }
}

/// Join a reader thread without ever blocking past `budget`. The abandoned
/// thread is detached; it exits on its own once the pipe finally closes. Bytes
/// it already read live in the shared buffer, so the caller still sees them.
fn join_within(handle: std::thread::JoinHandle<()>, budget: Duration) {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(handle.join());
    });
    let _ = rx.recv_timeout(budget);
}

/// SIGKILL the process group led by `pid` (the child was started with
/// `process_group(0)`, so its pgid equals its pid). Negative pid targets the
/// whole group. No libc dependency: the one symbol is declared here.
#[cfg(target_os = "linux")]
fn kill_process_group(pid: u32) {
    unsafe extern "C" {
        fn kill(pid: core::ffi::c_int, sig: core::ffi::c_int) -> core::ffi::c_int;
    }
    const SIGKILL: core::ffi::c_int = 9;
    unsafe {
        kill(-(pid as core::ffi::c_int), SIGKILL);
    }
}

#[cfg(not(target_os = "linux"))]
fn kill_process_group(_pid: u32) {
    // Best effort on non-Linux: the bounded join still prevents a hang.
}

pub(crate) fn canonical(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}