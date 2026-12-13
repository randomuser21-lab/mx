mod common;

use common::*;
use std::fs;
use std::process::{Child, Command, Stdio};

/// Start `mx lock acquire` in the background and return the child plus the
/// token id it printed, so a test can hold a slot while it asserts.
fn holding(project: &Project, args: &[&str]) -> (Child, String) {
    let mut command = Command::new(mx());
    command
        .args(args)
        .current_dir(&project.dir)
        .env(
            "PATH",
            format!(
                "{}:{}",
                project.dir.display(),
                std::env::var("PATH").unwrap()
            ),
        )
        // The same project-scoped store `Project::run` uses. Without it the
        // holder lands in the global state and `status` in a test sees nothing.
        .env("MX_STATE_MODE", "local")
        .env("MX_STATE_HOME", project.dir.join("state-home"))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // CLI-05: a non-TTY holder must bound itself with --ttl.
        .arg("--ttl")
        .arg("60s");
    scrub_worker_env(&mut command);
    let mut child = command.spawn().unwrap();
    let mut line = String::new();
    {
        use std::io::BufRead;
        let stdout = child.stdout.as_mut().unwrap();
        let mut reader = std::io::BufReader::new(stdout);
        reader.read_line(&mut line).unwrap();
    }
    // The line is `<token>  slot N`; the token is the first field.
    let token = line
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_string();
    (child, token)
}

#[test]
fn acquire_holds_until_the_holder_leaves_and_status_shows_it() {
    let p = Project::new("lock-hold");
    write_config(&p.dir);
    let (mut child, token) = holding(&p, &["lock", "acquire", "gpu", "--owner", "tester"]);
    assert!(token.starts_with("0-"), "{token}");
    let (ok, out, err) = p.run(&["lock", "status", "gpu"]);
    assert!(ok, "{err}");
    assert!(out.contains("1 held"), "{out}");
    assert!(out.contains("tester"), "{out}");
    child.kill().unwrap();
    child.wait().unwrap();
    // The kernel released the slot with the process: no stale lock to break.
    let (ok, out, err) = p.run(&["lock", "status", "gpu"]);
    assert!(ok, "{err}");
    assert!(out.contains("0 held"), "{out}");
}

#[test]
fn a_second_holder_waits_for_a_free_slot_and_times_out() {
    let p = Project::new("lock-wait");
    write_config(&p.dir);
    let (mut child, _) = holding(&p, &["lock", "acquire", "build"]);
    let (ok, _, err) = p.run(&["lock", "acquire", "build", "--ttl", "5s", "--wait", "1s"]);
    assert!(!ok, "a full lock must fail, not hang");
    assert!(err.contains("timed out"), "{err}");
    child.kill().unwrap();
    child.wait().unwrap();
}

/// The declared capacity is what the lock has, not what anyone happens to hold:
/// one holder on a four-token lock is a four-token lock with one token in use.
/// Reporting the largest slot file instead made `--slots 4` look like `--slots 1`.
#[test]
fn declared_slots_are_persisted_and_reported() {
    let p = Project::new("lock-capacity");
    write_config(&p.dir);
    let (mut child, token) = holding(&p, &["lock", "acquire", "gpu", "--slots", "4"]);
    assert!(token.starts_with("0-"), "{token}");
    let (ok, out, err) = p.run(&["lock", "status", "gpu", "--json"]);
    assert!(ok, "{err}");
    // The JSON shape is pinned: only the value of `slots` changed.
    assert!(out.contains("\"slots\":4"), "{out}");
    let (ok, out, err) = p.run(&["lock", "status", "gpu"]);
    assert!(ok, "{err}");
    assert!(out.contains("4 token(s)"), "{out}");
    assert!(out.contains("1 held"), "{out}");
    child.kill().unwrap();
    child.wait().unwrap();
    let _ = fs::remove_dir_all(p.dir.join(".mx"));
}

/// A lock grows, never shrinks: `--slots 8` on a four-token lock with a live
/// holder raises the capacity instead of being capped by what is taken.
#[test]
fn a_later_acquire_grows_the_reported_capacity() {
    let p = Project::new("lock-capacity-grow");
    write_config(&p.dir);
    let (mut child, _) = holding(&p, &["lock", "acquire", "gpu", "--slots", "4"]);
    let (ok, out, err) = p.run(&[
        "lock", "acquire", "gpu", "--slots", "8", "--ttl", "1s",
    ]);
    assert!(ok, "{err}");
    // Slot 0 is taken by the holder, so the new token lands on slot 1 of 8.
    assert!(out.contains("slot 1"), "{out}");
    let (ok, out, err) = p.run(&["lock", "status", "gpu", "--json"]);
    assert!(ok, "{err}");
    assert!(out.contains("\"slots\":8"), "{out}");
    child.kill().unwrap();
    child.wait().unwrap();
    let _ = fs::remove_dir_all(p.dir.join(".mx"));
}

/// A lock made before the capacity file existed has only slot files; status
/// keeps reporting the highest index + 1 for it instead of collapsing to zero.
#[test]
fn a_lock_without_a_capacity_file_keeps_the_old_reporting() {
    let p = Project::new("lock-capacity-legacy");
    write_config(&p.dir);
    let dir = p.dir.join(".mx").join("locks").join("legacy");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("slot-0.lock"), b"").unwrap();
    fs::write(dir.join("slot-1.lock"), b"").unwrap();
    let (ok, out, err) = p.run(&["lock", "status", "legacy", "--json"]);
    assert!(ok, "{err}");
    assert!(out.contains("\"slots\":2"), "{out}");
    let _ = fs::remove_dir_all(p.dir.join(".mx"));
}

#[test]
fn slots_two_let_two_holders_run_at_once() {
    let p = Project::new("lock-slots");
    write_config(&p.dir);
    let (mut a, first) = holding(&p, &["lock", "acquire", "gpu", "--slots", "2"]);
    let (mut b, second) = holding(&p, &["lock", "acquire", "gpu", "--slots", "2"]);
    assert!(first.starts_with("0-"), "{first}");
    assert!(second.starts_with("1-"), "{second}");
    let (ok, out, err) = p.run(&["lock", "status", "gpu", "--json"]);
    assert!(ok, "{err}");
    assert!(out.contains("\"slots\":2"), "{out}");
    a.kill().unwrap();
    a.wait().unwrap();
    b.kill().unwrap();
    b.wait().unwrap();
}

/// `-- CMD` is the shape that makes the lock usable from a script: the token
/// is held for exactly as long as the command runs, and its exit code is mx's.
#[test]
fn a_command_runs_under_the_lock_and_releases_it() {
    let p = Project::new("lock-cmd");
    write_config(&p.dir);
    let (ok, out, err) = p.run(&[
        "lock", "acquire", "build", "--slots", "2", "--", "sh", "-c", "echo ran",
    ]);
    assert!(ok, "{err}");
    assert_eq!(out.trim(), "ran", "mx must not print its token line on the CMD stdout: {out:?}");
    assert!(err.contains("\"token\":"), "token JSON must be on stderr: {err}");
    let (ok, out, err) = p.run(&["lock", "status", "build"]);
    assert!(ok, "{err}");
    assert!(out.contains("0 held"), "{out}");
}

/// A token id names a process. Releasing someone else's live token would break
/// the mutual exclusion the lock exists for, so it is refused.
#[test]
fn release_refuses_a_token_another_live_process_holds() {
    let p = Project::new("lock-release");
    write_config(&p.dir);
    let (mut child, token) = holding(&p, &["lock", "acquire", "build"]);
    let (ok, _, err) = p.run(&["lock", "release", "build", "--token", &token]);
    assert!(!ok, "releasing a live holder's token must fail");
    assert!(err.contains("only the holder"), "{err}");
    child.kill().unwrap();
    child.wait().unwrap();
    // The lock is free again, and the stale token is gone from the record.
    let (ok, out, err) = p.run(&["lock", "status", "build"]);
    assert!(ok, "{err}");
    assert!(out.contains("0 held"), "{out}");
}

/// The ttl is the only way a wedged but alive holder stops blocking: it leaves
/// on its own instead of waiting for a human to kill it.
#[test]
fn a_ttl_releases_the_slot_by_itself() {
    let p = Project::new("lock-ttl");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["lock", "acquire", "build", "--ttl", "1s"]);
    assert!(ok, "{err}");
    let (ok, out, err) = p.run(&["lock", "status", "build"]);
    assert!(ok, "{err}");
    assert!(out.contains("0 held"), "{out}");
    // The lock directory is project state, like every other mx artifact.
    assert!(p.dir.join(".mx").join("locks").join("build").is_dir());
    let _ = fs::remove_dir_all(p.dir.join(".mx"));
}

/// A ttl past `u64::MAX` seconds used to panic with a multiply overflow
/// (`value * 3600`); the dist profile aborts on panic, so a worker could take
/// mx down with one argv. The parse now saturates: a ttl that large means
/// "never expires", which is what the holder asked for in effect.
#[test]
fn a_ttl_past_u64_max_seconds_does_not_panic() {
    let p = Project::new("lock-ttl-overflow");
    write_config(&p.dir);
    // Run under `-- CMD` so the acquire completes instead of holding the slot
    // until a ttl that outlives the universe. The point is the parse: the
    // multiply used to panic before anything else ran.
    let (ok, out, err) = p.run(&[
        "lock",
        "acquire",
        "big",
        "--ttl",
        "18446744073709551615h",
        "--owner",
        "t",
        "--",
        "sh",
        "-c",
        "echo ran",
    ]);
    assert!(ok, "{err}\n{out}");
    assert!(out.contains("ran"), "{out}");
    // The slot is free again: the holder left with its command.
    let (ok, out, err) = p.run(&["lock", "status", "big"]);
    assert!(ok, "{err}");
    assert!(out.contains("0 held"), "{out}");
}

/// CLI-05: without --ttl and without `-- CMD`, a non-interactive acquire
/// would park forever holding the token. Refused before taking one.
#[test]
fn acquire_without_ttl_or_command_is_refused_in_a_non_tty() {
    let p = Project::new("lock-notty");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["lock", "acquire", "build"]);
    assert!(!ok, "an unbounded non-TTY acquire must be refused");
    assert!(err.contains("--ttl"), "{err}");
    assert!(err.contains("-- CMD"), "{err}");
    // A refusal leaves no lock behind, and `status` says so instead of
    // creating the directory it reports on: a typo used to read as `0 held`.
    let (ok, _, err) = p.run(&["lock", "status", "build"]);
    assert!(!ok, "a lock nobody took has no status");
    assert!(err.contains("no such lock `build`"), "{err}");
}

/// CLI-02: a bare `mx lock` prints its help at exit 0, like objective and
/// feedback, instead of a usage error.
#[test]
fn bare_lock_prints_help_at_exit_zero() {
    let p = Project::new("lock-bare");
    write_config(&p.dir);
    let (ok, out, err) = p.run(&["lock"]);
    assert!(ok, "{err}");
    assert!(out.contains("mx lock acquire"), "{out}");
}
