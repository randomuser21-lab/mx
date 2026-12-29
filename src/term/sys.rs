//! Low-level tty plumbing: `stty` save/restore, window size via the
//! `TIOCGWINSZ` ioctl, a `poll(2)` readability probe, and draining bytes that
//! are already waiting on the tty. Linux-only pieces fall back to no-ops on
//! other platforms.
//!
//! TUI-01/TUI-04 live here too: the saved kernel termios and tty fd the
//! fatal-signal handlers and the panic hook restore from (the `dist`
//! profile sets `panic = "abort"`, so `Drop` never runs there), the
//! self-pipe the `SIGWINCH` handler writes to, and `poll` hangup
//! detection. The handlers only use async-signal-safe operations
//! (atomic loads/stores, `write(2)`, the `TCSETS` ioctl, `signal` +
//! `raise`): no allocation, no locking, no `stty` subprocess.

use std::fs::File;
use std::io::{self, Read};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::{Once, OnceLock};

pub(super) fn stty(args: &[&str]) -> io::Result<()> {
    let tty = File::open("/dev/tty").ok();
    let mut cmd = Command::new("stty");
    cmd.args(args).stdout(Stdio::null()).stderr(Stdio::null());
    if let Some(tty) = tty {
        cmd.stdin(Stdio::from(tty));
    }
    let status = cmd.status()?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other("stty failed"))
    }
}

pub(super) fn stty_save() -> Option<String> {
    let tty = File::open("/dev/tty").ok()?;
    let out = Command::new("stty")
        .arg("-g")
        .stdin(Stdio::from(tty))
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

/// Reject a zero row or column, as `stty size` used to. Pure, so it can be
/// tested without a tty. Returns `(cols, rows)`.
fn winsize_dims(ws_row: u16, ws_col: u16) -> Option<(usize, usize)> {
    if ws_row == 0 || ws_col == 0 {
        None
    } else {
        Some((ws_col as usize, ws_row as usize))
    }
}

#[cfg(target_os = "linux")]
const TIOCGWINSZ: core::ffi::c_ulong = 0x5413;

#[cfg(target_os = "linux")]
#[repr(C)]
struct Winsize {
    ws_row: u16,
    ws_col: u16,
    ws_xpixel: u16,
    ws_ypixel: u16,
}

#[cfg(target_os = "linux")]
unsafe extern "C" {
    fn ioctl(fd: core::ffi::c_int, request: core::ffi::c_ulong, ...) -> core::ffi::c_int;
}

#[cfg(target_os = "linux")]
#[repr(C)]
struct PollFd {
    fd: core::ffi::c_int,
    events: core::ffi::c_short,
    revents: core::ffi::c_short,
}

#[cfg(target_os = "linux")]
const POLLIN: core::ffi::c_short = 0x001;
#[cfg(target_os = "linux")]
const POLLERR: core::ffi::c_short = 0x008;
#[cfg(target_os = "linux")]
const POLLHUP: core::ffi::c_short = 0x010;

#[cfg(target_os = "linux")]
unsafe extern "C" {
    fn poll(
        fds: *mut PollFd,
        nfds: core::ffi::c_ulong,
        timeout: core::ffi::c_int,
    ) -> core::ffi::c_int;
}

fn poll_timeout_ms(timeout: std::time::Duration) -> core::ffi::c_int {
    let millis = timeout.as_millis();
    if millis > core::ffi::c_int::MAX as u128 {
        core::ffi::c_int::MAX
    } else {
        millis as core::ffi::c_int
    }
}

/// True when `fd` is worth reading (or worth noticing) within `timeout`:
/// input arrived, or the descriptor hung up / errored. `POLLHUP` and
/// `POLLERR` are always reported by `poll(2)` regardless of the event
/// mask, and counting them here is what lets a caller wake up on a tty
/// hangup instead of sleeping through it and then spinning on empty
/// reads (TUI-04). A hangup is not by itself EOF for every descriptor
/// kind, so callers that care distinguish it with [`poll_hung_up`].
#[cfg(target_os = "linux")]
pub(super) fn poll_readable(fd: core::ffi::c_int, timeout: std::time::Duration) -> bool {
    poll_any_readable(&[fd], timeout)
}

#[cfg(not(target_os = "linux"))]
pub(super) fn poll_readable(_fd: core::ffi::c_int, _timeout: std::time::Duration) -> bool {
    false
}

/// [`poll_readable`] over several descriptors: true when any of them is
/// readable or hung up within `timeout`. The terminal polls the tty and
/// the `SIGWINCH` self-pipe together, so a resize wakes the wait even
/// though the tty itself has no input (TUI-04).
#[cfg(target_os = "linux")]
pub(super) fn poll_any_readable(fds: &[core::ffi::c_int], timeout: std::time::Duration) -> bool {
    if fds.is_empty() {
        return false;
    }
    let mut pfds: Vec<PollFd> = fds
        .iter()
        .map(|&fd| PollFd {
            fd,
            events: POLLIN,
            revents: 0,
        })
        .collect();
    let rc = unsafe {
        poll(
            pfds.as_mut_ptr(),
            pfds.len() as core::ffi::c_ulong,
            poll_timeout_ms(timeout),
        )
    };
    rc > 0
        && pfds
            .iter()
            .any(|pfd| (pfd.revents & (POLLIN | POLLHUP | POLLERR)) != 0)
}

#[cfg(not(target_os = "linux"))]
pub(super) fn poll_any_readable(_fds: &[core::ffi::c_int], _timeout: std::time::Duration) -> bool {
    false
}

/// True when `fd` is at hangup/error right now (zero-timeout probe).
/// This is the provable EOF/HUP signal TUI-04 asks for: on the raw tty
/// (`min 0 time 0`) a plain `read` returning 0 also means "no input
/// yet", so the read result alone can never distinguish hangup from an
/// idle terminal — `poll` revents can.
#[cfg(target_os = "linux")]
pub(super) fn poll_hung_up(fd: core::ffi::c_int) -> bool {
    let mut pfd = PollFd {
        fd,
        events: 0,
        revents: 0,
    };
    let rc = unsafe { poll(&raw mut pfd, 1, 0) };
    rc > 0 && (pfd.revents & (POLLHUP | POLLERR)) != 0
}

#[cfg(not(target_os = "linux"))]
pub(super) fn poll_hung_up(_fd: core::ffi::c_int) -> bool {
    false
}

/// Collect the bytes readable on `input` right now, at most `max`, stopping at
/// the first would-block or EOF so a slow terminal can never stall the caller.
#[cfg(target_os = "linux")]
pub(super) fn drain_ready(mut input: &File, max: usize) -> Vec<u8> {
    use std::os::unix::io::AsRawFd;
    let fd = input.as_raw_fd();
    let mut out = Vec::new();
    let mut buf = [0u8; 4096];
    while out.len() < max {
        if !poll_readable(fd, std::time::Duration::ZERO) {
            break;
        }
        let want = (max - out.len()).min(buf.len());
        match input.read(&mut buf[..want]) {
            // EOF and a would-block/other error both end this drain.
            Ok(0) | Err(_) => break,
            Ok(n) => out.extend_from_slice(&buf[..n]),
        }
    }
    out
}

#[cfg(not(target_os = "linux"))]
pub(super) fn drain_ready(_input: &File, _max: usize) -> Vec<u8> {
    Vec::new()
}

pub(super) fn tty_size(input: &File) -> Option<(usize, usize)> {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::io::AsRawFd;
        let mut ws = Winsize {
            ws_row: 0,
            ws_col: 0,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let rc = unsafe { ioctl(input.as_raw_fd(), TIOCGWINSZ, &mut ws) };
        if rc != 0 {
            return None;
        }
        winsize_dims(ws.ws_row, ws.ws_col)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = input;
        None
    }
}

/// The kernel `struct termios` as the `TCGETS`/`TCSETS` ioctls carry it
/// on Linux (asm-generic `termbits.h`): four `tcflag_t` words, `c_line`,
/// then the 19 kernel `c_cc` bytes — 36 bytes total, no padding. This is
/// the kernel ABI every architecture with the generic layout shares; it
/// is intentionally *not* the larger glibc `struct termios` (32 `c_cc`
/// slots plus speed fields), because `tcsetattr` through glibc would
/// need that layout while the raw ioctl does not. Only ever fed to
/// `TCGETS`/`TCSETS` on the same machine that captured it.
pub(super) type SavedTermios = [u8; 36];

#[cfg(target_os = "linux")]
const TCGETS: core::ffi::c_ulong = 0x5401;
#[cfg(target_os = "linux")]
const TCSETS: core::ffi::c_ulong = 0x5402;

/// Capture the tty's termios straight from the kernel, before raw mode
/// replaces it. `None` on any failure (not a tty, non-Linux): the
/// signal/panic restore then falls back to writing the screen-restore
/// escapes alone, and the normal `Drop` path still restores through the
/// saved `stty -g` string as it always has.
#[cfg(target_os = "linux")]
pub(super) fn capture_termios(input: &File) -> Option<SavedTermios> {
    use std::os::unix::io::AsRawFd;
    let mut buf = [0u8; 36];
    let rc = unsafe { ioctl(input.as_raw_fd(), TCGETS, buf.as_mut_ptr()) };
    if rc != 0 {
        None
    } else {
        Some(buf)
    }
}

#[cfg(not(target_os = "linux"))]
pub(super) fn capture_termios(_input: &File) -> Option<SavedTermios> {
    None
}

/// Put `saved` back with `TCSETS`. Returns false when the fd is not a
/// tty (a pipe in tests) or the ioctl failed; callers treat failure as
/// best-effort — the screen escapes still go out.
#[cfg(target_os = "linux")]
pub(super) fn restore_termios(fd: core::ffi::c_int, saved: &SavedTermios) -> bool {
    let rc = unsafe { ioctl(fd, TCSETS, saved.as_ptr()) };
    rc == 0
}

#[cfg(not(target_os = "linux"))]
pub(super) fn restore_termios(_fd: core::ffi::c_int, _saved: &SavedTermios) -> bool {
    false
}

// ---------------------------------------------------------------------
// Signal / panic restore state (TUI-01) and the SIGWINCH self-pipe
// (TUI-04).
//
// Everything the handlers touch is lock-free atomics plus raw syscalls:
// a handler that tried to lock a `Mutex` the interrupted code might
// hold would deadlock the process instead of restoring it. The saved
// termios travels as five `AtomicU64` words (36 bytes, host byte order —
// capture and restore always happen on the same machine).

static RESTORE_FD: AtomicI32 = AtomicI32::new(-1);
static WINCH_WRITE_FD: AtomicI32 = AtomicI32::new(-1);
static WINCH_PENDING: AtomicBool = AtomicBool::new(false);
static SAVED_TERMIOS_VALID: AtomicBool = AtomicBool::new(false);
static SAVED_TERMIOS_WORDS: [AtomicU64; 5] = [
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
];

fn pack_termios(saved: &SavedTermios) {
    for (i, word) in SAVED_TERMIOS_WORDS.iter().enumerate() {
        let mut bytes = [0u8; 8];
        let start = i * 8;
        if start < saved.len() {
            let take = (saved.len() - start).min(8);
            bytes[..take].copy_from_slice(&saved[start..start + take]);
        }
        word.store(u64::from_ne_bytes(bytes), Ordering::SeqCst);
    }
}

fn load_termios() -> Option<SavedTermios> {
    if !SAVED_TERMIOS_VALID.load(Ordering::SeqCst) {
        return None;
    }
    let mut saved = [0u8; 36];
    for (i, word) in SAVED_TERMIOS_WORDS.iter().enumerate() {
        let bytes = word.load(Ordering::SeqCst).to_ne_bytes();
        let start = i * 8;
        if start < saved.len() {
            let take = (saved.len() - start).min(8);
            saved[start..start + take].copy_from_slice(&bytes[..take]);
        }
    }
    Some(saved)
}

/// Publish the fd + saved termios the fatal handlers and the panic hook
/// restore from, and the `SIGWINCH` self-pipe write end. The fd is
/// stored last (`SeqCst`): a handler only ever acts when it observes a
/// valid fd, by which point the words it needs are already published.
pub(super) fn register_restore_state(
    fd: core::ffi::c_int,
    saved: Option<&SavedTermios>,
    winch_write_fd: Option<core::ffi::c_int>,
) {
    WINCH_PENDING.store(false, Ordering::SeqCst);
    match saved {
        Some(saved) => {
            pack_termios(saved);
            SAVED_TERMIOS_VALID.store(true, Ordering::SeqCst);
        }
        None => SAVED_TERMIOS_VALID.store(false, Ordering::SeqCst),
    }
    WINCH_WRITE_FD.store(winch_write_fd.unwrap_or(-1), Ordering::SeqCst);
    RESTORE_FD.store(fd, Ordering::SeqCst);
}

/// Withdraw the restore target without forgetting the saved termios:
/// used by `Terminal::suspend`, where the tty has already been handed
/// back and there is nothing left to restore if a signal arrives while
/// a `tmux attach` child owns the screen.
pub(super) fn suspend_restore_state() {
    RESTORE_FD.store(-1, Ordering::SeqCst);
}

/// Forget every restore target. Called from `Terminal::drop` after the
/// normal restore, so a late panic or signal can never write to an fd
/// number the process has since reused for something else.
pub(super) fn clear_restore_state() {
    RESTORE_FD.store(-1, Ordering::SeqCst);
    WINCH_WRITE_FD.store(-1, Ordering::SeqCst);
    SAVED_TERMIOS_VALID.store(false, Ordering::SeqCst);
    WINCH_PENDING.store(false, Ordering::SeqCst);
}

/// Whether a `SIGWINCH` arrived since the last check; clears the flag.
/// Belt and braces next to the self-pipe: a signal that lands while the
/// loop is drawing (nothing is polling) still makes the next wait
/// return at once instead of sleeping out its timeout.
pub(super) fn winch_pending_take() -> bool {
    WINCH_PENDING.swap(false, Ordering::SeqCst)
}

#[cfg(target_os = "linux")]
unsafe extern "C" {
    fn write(fd: core::ffi::c_int, buf: *const core::ffi::c_void, count: usize) -> isize;
    fn signal(signum: core::ffi::c_int, handler: usize) -> usize;
    fn raise(signum: core::ffi::c_int) -> core::ffi::c_int;
    fn _exit(status: core::ffi::c_int) -> !;
    fn sigemptyset(set: *mut SigSet) -> core::ffi::c_int;
    fn sigaddset(set: *mut SigSet, signum: core::ffi::c_int) -> core::ffi::c_int;
    fn pthread_sigmask(
        how: core::ffi::c_int,
        set: *const SigSet,
        old: *mut SigSet,
    ) -> core::ffi::c_int;
    fn pipe2(fds: *mut core::ffi::c_int, flags: core::ffi::c_int) -> core::ffi::c_int;
    fn fcntl(
        fd: core::ffi::c_int,
        cmd: core::ffi::c_int,
        arg: core::ffi::c_int,
    ) -> core::ffi::c_int;
}

/// Write all of `bytes` to `fd`, best effort. On Linux this is the raw
/// `write(2)` loop the signal handler needs; everywhere else a borrowed
/// `File` (never owned, never closed here) does the same job.
#[cfg(target_os = "linux")]
fn write_all_fd(fd: core::ffi::c_int, bytes: &[u8]) {
    let mut written = 0usize;
    while written < bytes.len() {
        let n = unsafe { write(fd, bytes[written..].as_ptr().cast(), bytes.len() - written) };
        if n <= 0 {
            break;
        }
        written += n as usize;
    }
}

#[cfg(not(target_os = "linux"))]
fn write_all_fd(fd: core::ffi::c_int, bytes: &[u8]) {
    use std::io::Write as _;
    use std::os::unix::io::FromRawFd;
    if fd < 0 {
        return;
    }
    let mut file = std::mem::ManuallyDrop::new(unsafe { File::from_raw_fd(fd) });
    let _ = file.write_all(bytes);
}

/// Restore one tty fd: saved termios first, then the leave-screen
/// escape bytes ([`super::RESTORE_SEQ`], the same stream
/// `Terminal::leave_screen` writes on the normal path). Shared by the
/// fatal-signal handler and the panic hook.
fn restore_terminal_fd(fd: core::ffi::c_int, saved: Option<&SavedTermios>) {
    if let Some(saved) = saved {
        let _ = restore_termios(fd, saved);
    }
    write_all_fd(fd, super::RESTORE_SEQ);
}

/// The restore the panic hook runs. A no-op when no terminal is
/// registered (before `Terminal::new`, after its drop, or while
/// suspended for a `tmux attach`).
pub(super) fn restore_terminal_from_globals() {
    let fd = RESTORE_FD.load(Ordering::SeqCst);
    if fd >= 0 {
        restore_terminal_fd(fd, load_termios().as_ref());
    }
}

/// glibc's and musl's `sigset_t` on Linux: 1024 bits, opaque.
#[cfg(target_os = "linux")]
#[repr(C)]
struct SigSet([core::ffi::c_ulong; 1024 / core::ffi::c_ulong::BITS as usize]);

/// `SIGINT`/`SIGTERM`/`SIGHUP`: restore, then die *by* the signal.
/// Resetting the disposition to `SIG_DFL` and re-raising keeps the
/// wait-status a shell expects (killed by the signal, not a plain
/// exit code). The signal is blocked while its own handler runs, so the
/// raised one stays pending until it is unblocked here; `_exit` is only the
/// fallback if one of these calls fails. Nothing here allocates or locks.
#[cfg(target_os = "linux")]
extern "C" fn fatal_signal_handler(sig: core::ffi::c_int) {
    let fd = RESTORE_FD.load(Ordering::SeqCst);
    if fd >= 0 {
        restore_terminal_fd(fd, load_termios().as_ref());
    }
    unsafe {
        signal(sig, SIG_DFL);
        raise(sig);
        let mut set = SigSet([0; 1024 / core::ffi::c_ulong::BITS as usize]);
        sigemptyset(&raw mut set);
        sigaddset(&raw mut set, sig);
        pthread_sigmask(SIG_UNBLOCK, &raw const set, std::ptr::null_mut());
        _exit(128 + sig);
    }
}

/// `SIGWINCH`: flag it and drop a byte in the self-pipe so a `poll`
/// waiting on the tty *and* the pipe wakes immediately. The write end
/// is `O_NONBLOCK`, so a full pipe degrades to the flag alone instead
/// of blocking inside a signal handler.
#[cfg(target_os = "linux")]
extern "C" fn winch_signal_handler(_sig: core::ffi::c_int) {
    WINCH_PENDING.store(true, Ordering::SeqCst);
    let fd = WINCH_WRITE_FD.load(Ordering::SeqCst);
    if fd >= 0 {
        let byte = b"w";
        unsafe {
            let _ = write(fd, byte.as_ptr().cast(), 1);
        }
    }
}

#[cfg(target_os = "linux")]
const SIG_DFL: usize = 0;
#[cfg(target_os = "linux")]
const SIG_ERR: usize = usize::MAX;
#[cfg(target_os = "linux")]
const SIG_UNBLOCK: core::ffi::c_int = 1;
#[cfg(target_os = "linux")]
const SIGHUP: core::ffi::c_int = 1;
#[cfg(target_os = "linux")]
const SIGINT: core::ffi::c_int = 2;
#[cfg(target_os = "linux")]
const SIGTERM: core::ffi::c_int = 15;
#[cfg(target_os = "linux")]
const SIGWINCH: core::ffi::c_int = 28;

/// Install the fatal-signal and `SIGWINCH` handlers. Returns false when
/// any `signal(2)` call failed; the terminal still works, it just loses
/// restore-on-signal. Idempotent: the dashboard installs once per
/// process, `Terminal::resume` only re-registers the restore state.
#[cfg(target_os = "linux")]
pub(super) fn install_signal_handlers(winch_write_fd: Option<core::ffi::c_int>) -> bool {
    if let Some(fd) = winch_write_fd {
        WINCH_WRITE_FD.store(fd, Ordering::SeqCst);
    }
    let mut ok = true;
    for sig in [SIGHUP, SIGINT, SIGTERM] {
        if unsafe { signal(sig, fatal_signal_handler as *const () as usize) } == SIG_ERR {
            ok = false;
        }
    }
    if unsafe { signal(SIGWINCH, winch_signal_handler as *const () as usize) } == SIG_ERR {
        ok = false;
    }
    ok
}

#[cfg(not(target_os = "linux"))]
pub(super) fn install_signal_handlers(_winch_write_fd: Option<core::ffi::c_int>) -> bool {
    false
}

/// The self-pipe `SIGWINCH` wakes: `(read, write)`, both close-on-exec,
/// the write end non-blocking (see [`winch_signal_handler`]). `None` on
/// non-Linux or pipe failure; the pending flag still covers the wake
/// case where the signal lands outside `poll`.
#[cfg(target_os = "linux")]
pub(super) fn winch_pipe() -> Option<(File, File)> {
    use std::os::unix::io::FromRawFd;
    const O_CLOEXEC: core::ffi::c_int = 0o2_000_000;
    const O_NONBLOCK: core::ffi::c_int = 0o4000;
    const F_GETFL: core::ffi::c_int = 3;
    const F_SETFL: core::ffi::c_int = 4;
    let mut fds = [0i32; 2];
    if unsafe { pipe2(fds.as_mut_ptr(), O_CLOEXEC) } != 0 {
        return None;
    }
    unsafe {
        let flags = fcntl(fds[1], F_GETFL, 0);
        if flags >= 0 {
            let _ = fcntl(fds[1], F_SETFL, flags | O_NONBLOCK);
        }
    }
    Some((unsafe { File::from_raw_fd(fds[0]) }, unsafe {
        File::from_raw_fd(fds[1])
    }))
}

#[cfg(not(target_os = "linux"))]
pub(super) fn winch_pipe() -> Option<(File, File)> {
    None
}

type PanicHook = Box<dyn Fn(&std::panic::PanicHookInfo<'_>) + Send + Sync>;
static PANIC_PREV: OnceLock<PanicHook> = OnceLock::new();
static PANIC_HOOK_INSTALLED: Once = Once::new();

/// Install the panic hook exactly once: restore the terminal from the
/// registered state, then chain to whatever hook was there before
/// (the default printer, or a test harness's). This is the
/// `panic = "abort"` path — `Drop` does not run there, so without the
/// hook the tty stays raw with its cursor hidden and bracketed paste
/// on. The unwind path is untouched: `Drop` still restores exactly as
/// before, and the hook's restore is idempotent if it also runs.
pub(super) fn install_panic_hook() {
    PANIC_HOOK_INSTALLED.call_once(|| {
        let prev = std::panic::take_hook();
        let _ = PANIC_PREV.set(prev);
        std::panic::set_hook(Box::new(|info| {
            restore_terminal_from_globals();
            if let Some(prev) = PANIC_PREV.get() {
                prev(info);
            }
        }));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn winsize_rejects_zero_rows_or_cols() {
        assert_eq!(winsize_dims(30, 100), Some((100, 30)));
        assert_eq!(winsize_dims(0, 100), None);
        assert_eq!(winsize_dims(30, 0), None);
        assert_eq!(winsize_dims(0, 0), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn wait_readable_reflects_pipe_input() {
        use std::io::Write as _;
        use std::os::unix::io::{AsRawFd, FromRawFd};

        let mut fds = [0i32; 2];
        let rc = unsafe { pipe(fds.as_mut_ptr()) };
        assert_eq!(rc, 0, "pipe(2) failed");
        let [read_fd, write_fd] = fds;

        // Empty pipe, zero timeout: nothing to read.
        assert!(!poll_readable(read_fd, std::time::Duration::ZERO));

        // After a write the read end reports readable.
        let mut writer = unsafe { File::from_raw_fd(write_fd) };
        writer.write_all(b"x").unwrap();
        assert!(poll_readable(
            read_fd,
            std::time::Duration::from_millis(100)
        ));
        drop(writer);

        // Read end is drained and at EOF: hangup now counts as
        // wakeable (TUI-04) so a caller blocked in `poll` notices the
        // closed peer instead of sleeping through it, and the hangup
        // probe names exactly that condition.
        let mut reader = unsafe { File::from_raw_fd(read_fd) };
        let mut buf = [0u8; 8];
        let _ = reader.read(&mut buf);
        assert!(poll_readable(reader.as_raw_fd(), std::time::Duration::ZERO));
        assert!(poll_hung_up(reader.as_raw_fd()));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn drain_ready_empties_what_an_attach_left() {
        use crate::term::FLUSH_PENDING_MAX;
        use std::io::Write as _;
        use std::os::unix::io::FromRawFd;

        let mut fds = [0i32; 2];
        let rc = unsafe { pipe(fds.as_mut_ptr()) };
        assert_eq!(rc, 0, "pipe(2) failed");
        let [read_fd, write_fd] = fds;

        let mut writer = unsafe { File::from_raw_fd(write_fd) };
        // An X10 mouse report: exactly the stray bytes a tmux attach leaves.
        writer.write_all(b"\x1b[?1000;1;1M").unwrap();

        let reader = unsafe { File::from_raw_fd(read_fd) };
        assert_eq!(drain_ready(&reader, FLUSH_PENDING_MAX), b"\x1b[?1000;1;1M");
        // Nothing left, so a second drain must not invent bytes.
        assert!(drain_ready(&reader, FLUSH_PENDING_MAX).is_empty());

        drop(writer);
    }

    /// The signal-global tests below are serialized on one lock: they
    /// share the process-wide restore state the real handlers use.
    #[cfg(target_os = "linux")]
    static SIGNAL_SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[cfg(target_os = "linux")]
    unsafe extern "C" {
        fn close(fd: core::ffi::c_int) -> core::ffi::c_int;
        fn fork() -> core::ffi::c_int;
        fn waitpid(
            pid: core::ffi::c_int,
            status: *mut core::ffi::c_int,
            options: core::ffi::c_int,
        ) -> core::ffi::c_int;
        fn openpty(
            amaster: *mut core::ffi::c_int,
            aslave: *mut core::ffi::c_int,
            name: *mut core::ffi::c_void,
            termp: *const core::ffi::c_void,
            winp: *const core::ffi::c_void,
        ) -> core::ffi::c_int;
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn poll_any_and_hung_up_distinguish_pipe_states() {
        use std::io::Write as _;
        use std::os::unix::io::FromRawFd;
        let mut fds = [0i32; 2];
        assert_eq!(unsafe { pipe(fds.as_mut_ptr()) }, 0);
        let [read_fd, write_fd] = fds;
        let mut writer = unsafe { File::from_raw_fd(write_fd) };
        let reader = unsafe { File::from_raw_fd(read_fd) };
        // Empty but open: nothing readable, not hung up.
        assert!(!poll_any_readable(&[read_fd], std::time::Duration::ZERO));
        assert!(!poll_hung_up(read_fd));
        writer.write_all(b"x").unwrap();
        assert!(poll_any_readable(
            &[read_fd],
            std::time::Duration::from_millis(100)
        ));
        assert!(!poll_hung_up(read_fd));
        drop(writer);
        // Peer closed: hangup is provable even though a read would
        // also return the last byte first. This is the distinction a
        // raw tty's `read == 0` cannot make (TUI-04).
        assert!(poll_hung_up(read_fd));
        let _ = reader;
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn termios_capture_restore_roundtrips_on_a_pty() {
        use std::os::unix::io::{AsRawFd, FromRawFd};
        let mut master = 0i32;
        let mut slave = 0i32;
        let rc = unsafe {
            openpty(
                &raw mut master,
                &raw mut slave,
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null(),
            )
        };
        assert_eq!(rc, 0, "openpty failed");
        let _master = unsafe { File::from_raw_fd(master) };
        let tty = unsafe { File::from_raw_fd(slave) };
        let original = capture_termios(&tty).expect("TCGETS on a pty slave");
        // Clear ICANON (0x2) in c_lflag, bytes 12..16, little-endian
        // host order — the same words raw mode starts from.
        let mut modified = original;
        let lflag = u32::from_ne_bytes(modified[12..16].try_into().unwrap());
        modified[12..16].copy_from_slice(&(lflag & !0x2u32).to_ne_bytes());
        assert!(restore_termios(tty.as_raw_fd(), &modified));
        assert_eq!(capture_termios(&tty), Some(modified));
        assert!(restore_termios(tty.as_raw_fd(), &original));
        assert_eq!(capture_termios(&tty), Some(original));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn winch_handler_sets_flag_and_wakes_the_pipe() {
        use std::io::Read as _;
        use std::os::unix::io::{AsRawFd, FromRawFd};
        let _guard = SIGNAL_SERIAL.lock().unwrap();
        let mut fds = [0i32; 2];
        assert_eq!(unsafe { pipe(fds.as_mut_ptr()) }, 0);
        let [read_fd, write_fd] = fds;
        register_restore_state(-1, None, Some(write_fd));
        assert!(!winch_pending_take());
        winch_signal_handler(SIGWINCH);
        assert!(
            winch_pending_take(),
            "pending flag must latch for a wait that starts after the signal"
        );
        assert!(!winch_pending_take());
        assert!(poll_readable(read_fd, std::time::Duration::ZERO));
        let mut reader = unsafe { File::from_raw_fd(read_fd) };
        let mut byte = [0u8; 1];
        assert_eq!(reader.read(&mut byte).unwrap(), 1);
        assert_eq!(byte, *b"w");
        clear_restore_state();
        unsafe {
            close(write_fd);
        }
        let _ = reader.as_raw_fd();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn restore_from_globals_writes_the_leave_screen_stream() {
        use std::io::Read as _;
        use std::os::unix::io::FromRawFd;
        let _guard = SIGNAL_SERIAL.lock().unwrap();
        let mut fds = [0i32; 2];
        assert_eq!(unsafe { pipe(fds.as_mut_ptr()) }, 0);
        let [read_fd, write_fd] = fds;
        register_restore_state(write_fd, None, None);
        restore_terminal_from_globals();
        clear_restore_state();
        // The write end is still open here, so read exactly what the
        // restore wrote instead of waiting for EOF.
        let mut reader = unsafe { File::from_raw_fd(read_fd) };
        let mut got = vec![0u8; super::super::RESTORE_SEQ.len()];
        let n = reader.read(&mut got).unwrap();
        assert_eq!(&got[..n], super::super::RESTORE_SEQ);
        unsafe {
            close(write_fd);
        }
    }

    /// TUI-01's core claim, proven in a forked child (the handler
    /// re-raises, so it cannot run in the test process itself): the
    /// fatal handler writes the leave-screen stream to the registered
    /// fd and the child dies *by* `SIGTERM`. The child installs the handler
    /// and raises the signal, because the kernel blocks a signal only while
    /// it delivers it, and only raw syscalls run between `fork` and `_exit`.
    #[cfg(target_os = "linux")]
    #[test]
    fn fatal_handler_restores_screen_and_reraises_in_child() {
        use std::io::Read as _;
        use std::os::unix::io::{AsRawFd, FromRawFd};
        let _guard = SIGNAL_SERIAL.lock().unwrap();
        let mut fds = [0i32; 2];
        assert_eq!(unsafe { pipe(fds.as_mut_ptr()) }, 0);
        let [read_fd, write_fd] = fds;
        register_restore_state(write_fd, None, None);
        let pid = unsafe { fork() };
        assert!(pid >= 0, "fork failed");
        if pid == 0 {
            unsafe {
                signal(SIGTERM, fatal_signal_handler as *const () as usize);
                raise(SIGTERM);
                _exit(99)
            };
        }
        clear_restore_state();
        unsafe {
            close(write_fd);
        }
        let mut status = 0i32;
        assert_eq!(unsafe { waitpid(pid, &raw mut status, 0) }, pid);
        // WIFSIGNALED with SIGTERM in the low 7 bits.
        assert_eq!(status & 0x7f, SIGTERM, "child status {status:#x}");
        assert!(poll_readable(read_fd, std::time::Duration::from_secs(2)));
        let mut reader = unsafe { File::from_raw_fd(read_fd) };
        let mut got = Vec::new();
        let _ = reader.read_to_end(&mut got);
        assert_eq!(got, super::super::RESTORE_SEQ);
        let _ = reader.as_raw_fd();
    }

    #[cfg(target_os = "linux")]
    unsafe extern "C" {
        fn pipe(fds: *mut core::ffi::c_int) -> core::ffi::c_int;
    }
}
