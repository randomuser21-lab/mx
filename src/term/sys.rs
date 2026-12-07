//! Low-level tty plumbing: `stty` save/restore, window size via the
//! `TIOCGWINSZ` ioctl, a `poll(2)` readability probe, and draining bytes that
//! are already waiting on the tty. Linux-only pieces fall back to no-ops on
//! other platforms.

use std::fs::File;
use std::io::{self, Read};
use std::process::{Command, Stdio};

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
unsafe extern "C" {
    fn poll(
        fds: *mut PollFd,
        nfds: core::ffi::c_ulong,
        timeout: core::ffi::c_int,
    ) -> core::ffi::c_int;
}

/// True when `fd` has input ready within `timeout`, false on timeout or error.
#[cfg(target_os = "linux")]
pub(super) fn poll_readable(fd: core::ffi::c_int, timeout: std::time::Duration) -> bool {
    let millis = timeout.as_millis();
    let timeout_ms: core::ffi::c_int = if millis > core::ffi::c_int::MAX as u128 {
        core::ffi::c_int::MAX
    } else {
        millis as core::ffi::c_int
    };
    let mut pfd = PollFd {
        fd,
        events: POLLIN,
        revents: 0,
    };
    let rc = unsafe { poll(&raw mut pfd, 1, timeout_ms) };
    rc > 0 && (pfd.revents & POLLIN) != 0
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
        let (read_fd, write_fd) = (fds[0], fds[1]);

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

        // Read end is drained and at EOF; a zero timeout stays false.
        let mut reader = unsafe { File::from_raw_fd(read_fd) };
        let mut buf = [0u8; 8];
        let _ = reader.read(&mut buf);
        assert!(!poll_readable(
            reader.as_raw_fd(),
            std::time::Duration::ZERO
        ));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn flush_pending_drains_and_echoes() {
        use crate::term::flush::FLUSH_PENDING_MAX;
        use std::io::Write as _;
        use std::os::unix::io::FromRawFd;

        let mut fds = [0i32; 2];
        let rc = unsafe { pipe(fds.as_mut_ptr()) };
        assert_eq!(rc, 0, "pipe(2) failed");
        let (read_fd, write_fd) = (fds[0], fds[1]);

        let mut writer = unsafe { File::from_raw_fd(write_fd) };
        // An X10 mouse report: exactly the stray bytes a tmux attach leaves.
        writer.write_all(b"\x1b[?1000;1;1M").unwrap();

        let reader = unsafe { File::from_raw_fd(read_fd) };
        assert_eq!(drain_ready(&reader, FLUSH_PENDING_MAX), b"\x1b[?1000;1;1M");
        // Nothing left, so a second drain must not invent bytes.
        assert!(drain_ready(&reader, FLUSH_PENDING_MAX).is_empty());

        drop(writer);
    }

    #[cfg(target_os = "linux")]
    unsafe extern "C" {
        fn pipe(fds: *mut core::ffi::c_int) -> core::ffi::c_int;
    }
}
