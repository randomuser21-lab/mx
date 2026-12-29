use std::process::Output;
use std::time::Duration;

use super::Tmux;

/// Upper bound on a single tmux subcommand. A wedged or absent server must
/// surface as an error, not block the dashboard's refresh thread forever.
const TMUX_TIMEOUT: Duration = Duration::from_secs(5);

/// Sanitized stderr of a failed tmux call. Every fallible method reports
/// through this one pipe so untrusted server text stays sanitized.
pub(super) fn stderr_of(out: &Output) -> String {
    crate::util::display_safe(String::from_utf8_lossy(&out.stderr).trim(), false)
}

/// The error for one failed tmux call named by its subcommand: the sanitized
/// stderr when the server answered one, otherwise a non-empty fallback so a
/// caller's `?` never surfaces an empty message (`Err("")` printed nothing at
/// all, the worst diagnostic a failure can have).
pub(super) fn tmux_error(op: &str, out: &Output) -> String {
    let err = stderr_of(out);
    if err.is_empty() {
        format!("tmux {op} failed (no error reported)")
    } else {
        err
    }
}

/// Read one child pipe to EOF on its own thread, so a command that writes more
/// than the ~64 KiB pipe buffer cannot wedge itself on a full pipe. The bytes
/// arrive on the returned channel.
fn spawn_reader<R: std::io::Read + Send + 'static>(
    pipe: Option<R>,
) -> std::sync::mpsc::Receiver<Vec<u8>> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut p) = pipe {
            let _ = p.read_to_end(&mut buf);
        }
        let _ = tx.send(buf);
    });
    rx
}

/// Upper bound on draining a child's stdout/stderr after it has exited. A
/// persistent helper can keep a pipe open (no EOF), so the wait must stay
/// bounded; 2 s is generous enough that a large output under scheduler
/// contention is fully collected, while a wedged pipe still resolves. The old
/// 200 ms bound could render a big-but-slow flush as empty output.
const COLLECT_TIMEOUT: Duration = Duration::from_secs(2);

/// Collect a reader thread's bytes, waiting at most `timeout`. On timeout the
/// thread is left to finish on its own and the call is an error: an answer mx
/// could not read is not an empty answer, which would list every worker as
/// stopped.
fn collect(rx: &std::sync::mpsc::Receiver<Vec<u8>>, timeout: Duration) -> Result<Vec<u8>, String> {
    rx.recv_timeout(timeout)
        .map_err(|_| "tmux exited but its output could not be read".to_string())
}

/// Drive an already-spawned child to completion under [`TMUX_TIMEOUT`],
/// draining stdout and stderr concurrently while polling. A wedged server is
/// killed at the deadline; a child emitting more than a pipe buffer is read
/// without being killed.
pub(super) fn drive(child: std::process::Child) -> Result<Output, String> {
    drive_until(child, TMUX_TIMEOUT, "")
}

/// Drive an already-spawned child to completion within `timeout`, draining
/// stdout and stderr concurrently while polling. A wedged server is killed at
/// the deadline; a child emitting more than a pipe buffer is read without being
/// killed. Split out from [`drive`] so the deadline path is testable without a
/// 5 s wait. `first_arg` is the subcommand the timeout message names
/// (`tmux capture-pane timed out after 5s`), so the operator knows which call
/// wedged; empty when the caller spawned no argv (never in production).
fn drive_until(
    mut child: std::process::Child,
    timeout: Duration,
    first_arg: &str,
) -> Result<Output, String> {
    let stdout_rx = spawn_reader(child.stdout.take());
    let stderr_rx = spawn_reader(child.stderr.take());
    // Bound every round-trip: a wedged server must not hang the caller
    // forever. Poll instead of a blocking `wait_with_output` so the child
    // can be killed at the deadline while the reader threads drain the pipes.
    let deadline = std::time::Instant::now() + timeout;
    let mut spin = 0u32;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if std::time::Instant::now() >= deadline => {
                let _ = child.kill();
                // Reap the killed child: this process is long-lived (the
                // dashboard), so an un-waited corpse would linger as a zombie
                // on every timed-out call.
                let _ = child.wait();
                return Err(if first_arg.is_empty() {
                    format!("tmux timed out after {}s", timeout.as_secs())
                } else {
                    format!("tmux {first_arg} timed out after {}s", timeout.as_secs())
                });
            }
            Ok(None) => {
                // Back off instead of napping a flat 10 ms: a fast child exits
                // inside the first rounds (the 0 ms floor a tmux subcommand
                // used to pay seven times over on `worker spawn`), and a slow
                // one still settles at the old ceiling so the syscall rate
                // stays where it was.
                match spin {
                    0 => std::hint::spin_loop(),
                    1 | 2 => std::thread::yield_now(),
                    3 | 4 => std::thread::sleep(Duration::from_micros(250)),
                    5..=7 => std::thread::sleep(Duration::from_millis(1)),
                    _ => std::thread::sleep(Duration::from_millis(10)),
                }
                spin = spin.saturating_add(1);
            }
            Err(e) => {
                return Err(format!(
                    "cannot wait for tmux: {}",
                    crate::util::display_safe(&e.to_string(), false)
                ));
            }
        }
    };
    Ok(Output {
        status,
        stdout: collect(&stdout_rx, COLLECT_TIMEOUT)?,
        stderr: collect(&stderr_rx, COLLECT_TIMEOUT)?,
    })
}

/// `(major, minor)` out of a `tmux -V` line such as `tmux 3.8`, via the
/// shared parser. `None` when the line carries no parseable version.
fn parse_version(raw: &str) -> Option<(u32, u32)> {
    let (major, minor, _) = crate::util::parse_version(raw)?;
    Some((major, minor))
}

impl Tmux {
    pub(crate) fn available(&self) -> bool {
        self.version_string().is_some()
    }

    /// The raw `-V` output, probed once per handle and cached *only when it
    /// answered*: a failed probe (a server still starting, a transient spawn
    /// failure) would otherwise be remembered forever and `available()` would
    /// report "no tmux" for the life of the handle. `None` after a failed
    /// probe, so the next call re-probes.
    fn version_string(&self) -> Option<String> {
        if let Some(cached) = self.version.get() {
            cached.clone()
        } else {
            let probed = self
                .run(["-V"])
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                .filter(|v| !v.is_empty());
            if let Some(v) = &probed {
                let _ = self.version.set(Some(v.clone()));
            }
            probed
        }
    }

    /// `(major, minor)` of the server, parsed once from `-V`. `None` when the
    /// version could not be read or parsed.
    pub(crate) fn version(&self) -> Option<(u32, u32)> {
        parse_version(&self.version_string()?)
    }
}
#[cfg(test)]
mod tests {
    use super::drive;

    #[test]
    fn collect_waits_past_the_old_200ms_bound() {
        // A reader that delivers after 500 ms must survive the production
        // bound: the old 200 ms collect dropped such output as empty.
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(500));
            let _ = tx.send(b"late output".to_vec());
        });
        let got = super::collect(&rx, super::COLLECT_TIMEOUT);
        assert_eq!(got.as_deref(), Ok(&b"late output"[..]));
    }

    /// P2-15: an output that never arrives is an error, not an empty answer.
    #[test]
    fn an_unreadable_output_is_an_error() {
        let (_tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
        assert!(super::collect(&rx, std::time::Duration::from_millis(1)).is_err());
    }

    #[test]
    fn large_output_is_drained_without_killing_the_child() {
        // 200 KiB is well past the ~64 KiB pipe buffer: a post-exit drain would
        // block the child on a full pipe and the deadline would kill it.
        let child = std::process::Command::new("sh")
            .arg("-c")
            .arg("head -c 204800 /dev/zero; echo done 1>&2")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let out = drive(child).expect("large output must not time out");
        assert!(out.status.success(), "child was killed: {out:?}");
        assert_eq!(out.stdout.len(), 204_800, "stdout was truncated");
        assert_eq!(out.stderr, &b"done\n"[..], "stderr was truncated");
    }

    #[test]
    fn timeout_kills_and_reaps_the_child() {
        // A child that outlives the deadline must be killed *and* reaped, or it
        // stays a zombie for the life of this long-running process.
        let child = std::process::Command::new("sh")
            .arg("-c")
            .arg("sleep 30")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let pid = child.id();
        let res = super::drive_until(child, std::time::Duration::from_millis(150), "sleep");
        assert!(res.is_err(), "the wedged child must time out");
        assert!(
            res.unwrap_err().contains("tmux sleep timed out"),
            "the timeout must name the subcommand"
        );
        // Once reaped, /proc/<pid> is gone; a zombie would still be there in
        // state Z. Poll briefly to let the kill land.
        let mut gone = false;
        for _ in 0..50 {
            if std::fs::read_to_string(format!("/proc/{pid}/stat")).is_err() {
                gone = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(gone, "killed child {pid} was not reaped (zombie)");
    }

    /// The empty-stderr fallback of `tmux_error`: a failure with no server
    /// answer must still carry a non-empty, operation-named message.
    #[test]
    fn tmux_error_names_the_operation_when_stderr_is_empty() {
        let mut out = std::process::Command::new("true").output().unwrap();
        out.stderr = Vec::new();
        assert_eq!(
            super::tmux_error("capture-pane", &out),
            "tmux capture-pane failed (no error reported)"
        );
    }

    /// `stderr_of` on invalid UTF-8 and raw control bytes: lossy conversion
    /// gives replacement characters, the sanitizer drops the ESC sequence.
    #[test]
    fn stderr_of_sanitizes_invalid_bytes_and_escapes() {
        // The raw bytes go through `cat`, not a shell `printf`: `sh` is dash on
        // Debian-family systems, its printf does not interpret `\x`, and the
        // test failed there while passing elsewhere. Writing the bytes to the
        // child's stdin tests `stderr_of` and nothing about the shell.
        use std::io::Write as _;
        let mut child = std::process::Command::new("sh")
            .args(["-c", "cat 1>&2"])
            .stdin(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(b"\xff\x1b[31mred\x1b[0m plain")
            .unwrap();
        let out = child.wait_with_output().unwrap();
        let err = super::stderr_of(&out);
        assert!(err.contains("red") && err.contains("plain"), "{err:?}");
        assert!(!err.contains('\x1b'), "ESC survived: {err:?}");
        assert!(
            err.contains('\u{fffd}'),
            "0xff lossy marker expected: {err:?}"
        );
    }
}
