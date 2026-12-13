//! `mx lock acquire|release|status`: the shared N-token semaphore. `acquire`
//! holds the token until it is killed, its `--ttl` passes, or the command after
//! `--` finishes, so a printed token is never free before the caller starts.

use super::{unknown_option, ArgCursor};
use crate::vocabulary::help::LOCK_HELP;
use crate::lock;
use crate::util;
use std::io::IsTerminal;
use std::path::Path;
/// `mx lock acquire|release|status`: the shared N-token semaphore.
///
/// `acquire` is the whole point: it holds the token until it is killed, until
/// `--ttl` passes, or until the command after `--` finishes. A token that is
/// printed and then dropped by process exit would be a lock that is free
/// before the caller starts working.
pub(crate) fn cmd_lock(root: &Path, args: &[String]) -> Result<i32, String> {
    let mut cursor = ArgCursor::new(args);
    let Some(sub) = cursor.next() else {
        // CLI-02: a bare group command prints its help at exit 0, like
        // `mx objective` and `mx feedback`, instead of a usage error.
        print!("{LOCK_HELP}");
        return Ok(0);
    };
    let rest = cursor.rest();
    match sub {
        "acquire" => cmd_lock_acquire(root, rest),
        "release" => cmd_lock_release(root, rest),
        "status" | "ls" => cmd_lock_status(root, rest),
        other => Err(format!(
            "unknown lock subcommand `{}`{}\n\n  usage: mx lock acquire|release|status NAME",
            util::display_safe(other, false),
            crate::commands::subcommand_suggestion("lock", other)
        )),
    }
}

fn cmd_lock_acquire(root: &Path, args: &[String]) -> Result<i32, String> {
    let mut name = None;
    let mut slots = 1usize;
    let mut wait = None;
    let mut ttl = None;
    let mut owner = std::env::var("MX_WORKER").unwrap_or_else(|_| "cli".to_string());
    let mut json = false;
    let mut command: Vec<String> = Vec::new();
    let mut cursor = ArgCursor::new(args);
    while let Some(arg) = cursor.next() {
        match arg {
            "--" => {
                // Free tail by position: everything after `--` is the
                // command, unscanned, exactly as the indexed slice was.
                command = cursor.take_rest().to_vec();
                if command.is_empty() && ttl.is_none() {
                    return Err("mx lock acquire NAME -- needs a command or --ttl".to_string());
                }
                break;
            }
            "--slots" => {
                let raw = cursor.flag_value("--slots needs a number")?;
                slots = raw
                    .parse()
                    .map_err(|_| format!("invalid --slots `{}`", util::display_safe(raw, false)))?;
                if slots == 0 {
                    return Err("invalid --slots `0` (must be at least 1)".to_string());
                }
            }
            "--wait" => {
                let raw = cursor.flag_value("--wait needs a duration")?;
                wait = Some(lock::parse_duration(raw).ok_or_else(|| {
                    format!("invalid --wait `{}`", util::display_safe(raw, false))
                })?);
            }
            "--ttl" => {
                let raw = cursor.flag_value("--ttl needs a duration")?;
                ttl = Some(lock::parse_duration(raw).ok_or_else(|| {
                    format!("invalid --ttl `{}`", util::display_safe(raw, false))
                })?);
            }
            "--owner" => {
                owner.clone_from(cursor.flag_value("--owner needs a name")?);
            }
            "--json" => {
                json = true;
            }
            other if ArgCursor::looks_like_option(other) => {
                return Err(unknown_option(
                    "lock",
                    other,
                    "usage: mx lock acquire NAME [--slots N] [--ttl D] [--wait D] [--owner NAME] [--json] [-- CMD]",
                ));
            }
            other => {
                if name.is_some() {
                    return Err(format!(
                        "unexpected argument `{}`",
                        util::display_safe(other, false)
                    ));
                }
                name = Some(other.to_string());
            }
        }
    }
    let name = name.ok_or("lock acquire needs a name")?;
    // CLI-05: in a non-interactive shell, acquiring without --ttl and
    // without `-- CMD` would park for an hour at a time with no terminal
    // to kill it from. Refuse before taking a token; a terminal holder
    // (a human who can Ctrl-C) keeps the park-until-killed behaviour.
    if command.is_empty() && ttl.is_none() && !std::io::stdout().is_terminal() {
        return Err(
            "mx lock acquire needs --ttl D or -- CMD in a non-interactive shell: without one it would park holding the token forever, with no terminal to kill it from"
                .to_string(),
        );
    }
    let token = lock::acquire(root, &name, slots, wait, &owner)?;
    let id = token.id();
    // CLI-05: the token as JSON always goes to stderr. Stdout is the
    // CMD's own output under `-- CMD`, so a token printed there polluted
    // it before the command even started. Without a command the stdout
    // token line is kept (plain, or JSON with --json) for the holder
    // invocation itself.
    eprintln!(
        "{{\"lock\":{},\"token\":{},\"slot\":{}}}",
        crate::registry::json_string(&name),
        crate::registry::json_string(&id),
        token.slot
    );
    if command.is_empty() {
        if json {
            println!(
                "{{\"lock\":{},\"token\":{},\"slot\":{}}}",
                crate::registry::json_string(&name),
                crate::registry::json_string(&id),
                token.slot
            );
        } else {
            println!("{}  slot {}", id, token.slot);
        }
    }
    if !command.is_empty() {
        let program = command.remove(0);
        let status = std::process::Command::new(&program).args(&command).status();
        drop(token);
        return Ok(match status {
            Ok(status) => status.code().unwrap_or(1),
            Err(e) => {
                return Err(format!(
                    "cannot run `{}`: {}",
                    util::display_safe(&program, false),
                    e
                ))
            }
        });
    }
    // The holder decides when it has held long enough; nobody else can.
    let Some(ttl) = ttl else {
        if !json {
            println!("holding; kill this process to release");
        }
        loop {
            std::thread::sleep(std::time::Duration::from_secs(3600));
        }
    };
    lock::hold(token, ttl);
    Ok(0)
}

fn cmd_lock_release(root: &Path, args: &[String]) -> Result<i32, String> {
    let mut name = None;
    let mut token = None;
    let mut cursor = ArgCursor::new(args);
    while let Some(arg) = cursor.next() {
        match arg {
            "--token" => {
                token = Some(cursor.flag_value("--token needs an id")?.clone());
            }
            other if ArgCursor::looks_like_option(other) => {
                return Err(unknown_option(
                    "lock",
                    other,
                    "usage: mx lock release NAME --token ID",
                ));
            }
            other => {
                if name.is_some() {
                    return Err(format!(
                        "unexpected argument `{}`",
                        util::display_safe(other, false)
                    ));
                }
                name = Some(other.to_string());
            }
        }
    }
    let name = name.ok_or("lock release needs a name")?;
    let token = token.ok_or("lock release needs --token ID (printed by acquire)")?;
    lock::release(root, &name, &token)?;
    Ok(0)
}

fn cmd_lock_status(root: &Path, args: &[String]) -> Result<i32, String> {
    let mut name = None;
    let mut json = false;
    let mut cursor = ArgCursor::new(args);
    while let Some(arg) = cursor.next() {
        match arg {
            "--json" => json = true,
            other if ArgCursor::looks_like_option(other) => {
                return Err(unknown_option(
                    "lock",
                    other,
                    "usage: mx lock status NAME [--json]",
                ));
            }
            other if name.is_none() => name = Some(other.to_string()),
            other => {
                return Err(format!(
                    "unexpected argument `{}`",
                    util::display_safe(other, false)
                ))
            }
        }
    }
    let name = name.ok_or("lock status needs a name")?;
    let status = lock::status(root, &name)?;
    if json {
        let held: Vec<String> = status
            .held
            .iter()
            .map(|h| {
                format!(
                    "{{\"slot\":{},\"owner\":{},\"pid\":{},\"age_secs\":{}}}",
                    h.slot,
                    crate::registry::json_string(&h.owner),
                    h.pid,
                    h.age_secs
                )
            })
            .collect();
        let waiting: Vec<String> = status
            .waiting
            .iter()
            .map(|w| {
                format!(
                    "{{\"pid\":{},\"seq\":{},\"age_secs\":{}}}",
                    w.pid, w.seq, w.age_secs
                )
            })
            .collect();
        println!(
            "{{\"lock\":{},\"slots\":{},\"held\":[{}],\"waiting\":[{}]}}",
            crate::registry::json_string(&status.name),
            status.slots,
            held.join(","),
            waiting.join(",")
        );
        return Ok(0);
    }
    println!(
        "{}  {} token(s), {} held, {} waiting",
        util::display_safe(&status.name, false),
        status.slots,
        status.held.len(),
        status.waiting.len()
    );
    for holder in &status.held {
        println!(
            "  slot {}  held by {} (pid {}) for {}s",
            holder.slot,
            util::display_safe(&holder.owner, false),
            holder.pid,
            holder.age_secs
        );
    }
    for waiter in &status.waiting {
        println!(
            "  waiting  pid {}  ticket {}  {}s",
            waiter.pid, waiter.seq, waiter.age_secs
        );
    }
    Ok(0)
}
