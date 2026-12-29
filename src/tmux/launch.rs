//! Getting a launch command, its environment and its directory through tmux
//! unchanged, whatever their size and bytes.

use std::path::{Path, PathBuf};

use super::Tmux;
use crate::util::{display_safe, shell_quote};

/// The largest argv, in bytes, one tmux request may carry. tmux refuses a
/// request that does not fit its 16 KiB message ("command too long"); the rest
/// is margin, see `send::SEND_KEYS_MAX_BYTES`.
const MAX_REQUEST_BYTES: usize = 14_000;

/// An environment value longer than this leaves the session environment for the
/// launch script when the whole set does not fit one request.
pub(super) const MAX_SESSION_ENV_VALUE: usize = 1_000;

/// Linux refuses to exec a program with one argument or environment string of
/// 128 KiB or more (`MAX_ARG_STRLEN`).
const MAX_EXEC_STRING: usize = 128 * 1024;

/// Refuse a launch no harness can be started with, before anything is stopped
/// or created. Below this limit [`write_script`] carries any size.
pub(crate) fn check_launch_size(command: &str, envs: &[(String, String)]) -> Result<(), String> {
    let largest = envs
        .iter()
        .map(|(key, value)| key.len() + value.len() + 1)
        .chain([command.len()])
        .max()
        .unwrap_or(0);
    if largest < MAX_EXEC_STRING {
        return Ok(());
    }
    Err(format!(
        "the launch command is too long ({} KiB, the limit is {} KiB): shorten the task, or put the text in a file and name it in the task",
        largest / 1024,
        MAX_EXEC_STRING / 1024
    ))
}

/// Whether `args` fits one tmux request.
pub(super) fn fits_request(args: &[String]) -> bool {
    args.iter().map(|arg| arg.len() + 1).sum::<usize>() <= MAX_REQUEST_BYTES
}

/// Write the launch as a private script in `dir`. The script removes itself
/// first: it holds the task, and nothing else would clean it up.
pub(super) fn write_script(
    dir: &Path,
    session: &str,
    command: &str,
    envs: &[&(String, String)],
) -> Result<PathBuf, String> {
    use std::fmt::Write as _;
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    let mut text = String::from("rm -f -- \"$0\"\n");
    for (key, value) in envs {
        let _ = writeln!(text, "export {key}={}", shell_quote(value));
    }
    // `exec`: the pane must run the harness itself, as it does without a
    // script. A launch command is one program and its quoted arguments.
    let _ = writeln!(text, "exec {command}");
    let path = dir.join(format!("{session}-{}.sh", crate::util::random_id()));
    crate::util::ensure_dir(dir)
        .and_then(|()| {
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)
        })
        .and_then(|mut file| file.write_all(text.as_bytes()))
        .map_err(|e| {
            let _ = std::fs::remove_file(&path);
            format!(
                "cannot write the launch script {}: {}",
                display_safe(&path.display().to_string(), false),
                display_safe(&e.to_string(), false)
            )
        })?;
    Ok(path)
}

/// `dir` as a `-c` argument. tmux expands formats there, so `C#Sharp` lost a
/// part of its name and `#(cmd)` ran a command. `##` is a literal `#`, except
/// in a run of `#` before `[`, which tmux copies as it is.
pub(super) fn start_directory(dir: &str) -> String {
    let mut out = String::with_capacity(dir.len());
    let mut rest = dir;
    while let Some(at) = rest.find('#') {
        let (before, tail) = rest.split_at(at);
        let after = tail.trim_start_matches('#');
        let hashes = &tail[..tail.len() - after.len()];
        out.push_str(before);
        out.push_str(hashes);
        if !after.starts_with('[') {
            out.push_str(hashes);
        }
        rest = after;
    }
    out.push_str(rest);
    Tmux::escape_trailing_semicolon(&out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_start_directory_reaches_tmux_as_a_literal_path() {
        assert_eq!(start_directory("/tmp/plain"), "/tmp/plain");
        assert_eq!(start_directory("/tmp/C#Sharp"), "/tmp/C##Sharp");
        assert_eq!(start_directory("/tmp/#(touch x)"), "/tmp/##(touch x)");
        assert_eq!(start_directory("/tmp/a##b"), "/tmp/a####b");
        assert_eq!(start_directory("/tmp/x#[y"), "/tmp/x#[y");
        assert_eq!(start_directory("/tmp/end;"), "/tmp/end\\;");
    }

    /// The script is private, and running it removes it before the harness
    /// gets its exact arguments and environment.
    #[test]
    fn a_launch_script_is_private_and_removes_itself() {
        use std::os::unix::fs::PermissionsExt as _;
        let root = crate::util::TempRoot::new("launch-script");
        let long = format!("it's \"{}\" $HOME `x`\nend", "a".repeat(20_000));
        let command = format!("printf %s {}", shell_quote(&long));
        let env = ("MX_BRIEF".to_string(), long.clone());
        let path = write_script(root.as_ref(), "mx-w", &command, &[&env]).unwrap();
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        let out = std::process::Command::new("/bin/sh")
            .arg(&path)
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), long);
        assert!(!path.exists(), "the script outlived its launch");
    }

    #[test]
    fn a_launch_linux_cannot_exec_is_refused_up_front() {
        assert!(check_launch_size(&"x".repeat(100_000), &[]).is_ok());
        assert!(check_launch_size(&"x".repeat(200_000), &[]).is_err());
        let brief = [("MX_BRIEF".to_string(), "x".repeat(200_000))];
        assert!(check_launch_size("claude", &brief).is_err());
    }
}
