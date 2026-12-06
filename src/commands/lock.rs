//! `mx lock acquire|release|status`: the shared N-token semaphore. `acquire`
//! holds the token until it is killed, its `--ttl` passes, or the command after
//! `--` finishes, so a printed token is never free before the caller starts.

use crate::lock;
use crate::util;
use std::path::Path;
/// `mx lock acquire|release|status`: the shared N-token semaphore.
///
/// `acquire` is the whole point: it holds the token until it is killed, until
/// `--ttl` passes, or until the command after `--` finishes. A token that is
/// printed and then dropped by process exit would be a lock that is free
/// before the caller starts working.
pub(crate) fn cmd_lock(root: &Path, args: &[String]) -> Result<i32, String> {
    let Some(sub) = args.first() else {
        return Err(
            "usage: mx lock acquire|release|status NAME\n  run `mx lock --help`".to_string(),
        );
    };
    let rest = &args[1..];
    match sub.as_str() {
        "acquire" => cmd_lock_acquire(root, rest),
        "release" => cmd_lock_release(root, rest),
        "status" | "ls" => cmd_lock_status(root, rest),
        other => Err(format!(
            "unknown lock subcommand `{}`\n\n  usage: mx lock acquire|release|status NAME",
            util::display_safe(other, false)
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
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--" => {
                command = args[i + 1..].to_vec();
                if command.is_empty() && ttl.is_none() {
                    return Err("mx lock acquire NAME -- needs a command or --ttl".to_string());
                }
                break;
            }
            "--slots" => {
                let raw = args.get(i + 1).ok_or("--slots needs a number")?;
                slots = raw
                    .parse()
                    .map_err(|_| format!("invalid --slots `{}`", util::display_safe(raw, false)))?;
                if slots == 0 {
                    return Err("invalid --slots `0` (must be at least 1)".to_string());
                }
                i += 2;
            }
            "--wait" => {
                let raw = args.get(i + 1).ok_or("--wait needs a duration")?;
                wait = Some(lock::parse_duration(raw).ok_or_else(|| {
                    format!("invalid --wait `{}`", util::display_safe(raw, false))
                })?);
                i += 2;
            }
            "--ttl" => {
                let raw = args.get(i + 1).ok_or("--ttl needs a duration")?;
                ttl = Some(lock::parse_duration(raw).ok_or_else(|| {
                    format!("invalid --ttl `{}`", util::display_safe(raw, false))
                })?);
                i += 2;
            }
            "--owner" => {
                owner = args.get(i + 1).ok_or("--owner needs a name")?.clone();
                i += 2;
            }
            "--json" => {
                json = true;
                i += 1;
            }
            other if other.starts_with('-') => {
                return Err(format!(
                    "unknown lock option `{}`\n\n  usage: mx lock acquire NAME [--slots N] [--ttl D] [--wait D] [--owner NAME] [--json] [-- CMD]",
                    util::display_safe(other, false)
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
                i += 1;
            }
        }
    }
    let name = name.ok_or("lock acquire needs a name")?;
    let token = lock::acquire(root, &name, slots, wait, &owner)?;
    let id = token.id();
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
    match ttl {
        // The holder decides when it has held long enough; nobody else can.
        Some(ttl) => lock::hold(token, ttl),
        None => {
            if !json {
                println!("holding; kill this process to release");
            }
            loop {
                std::thread::sleep(std::time::Duration::from_secs(3600));
            }
        }
    }
    Ok(0)
}

fn cmd_lock_release(root: &Path, args: &[String]) -> Result<i32, String> {
    let mut name = None;
    let mut token = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--token" => {
                token = Some(args.get(i + 1).ok_or("--token needs an id")?.clone());
                i += 2;
            }
            other if other.starts_with('-') => {
                return Err(format!(
                    "unknown lock option `{}`\n\n  usage: mx lock release NAME --token ID",
                    util::display_safe(other, false)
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
                i += 1;
            }
        }
    }
    let name = name.ok_or("lock release needs a name")?;
    let token = token.ok_or("lock release needs --token ID (printed by acquire)")?;
    lock::release(root, &name, token)?;
    Ok(0)
}

fn cmd_lock_status(root: &Path, args: &[String]) -> Result<i32, String> {
    let mut name = None;
    let mut json = false;
    for arg in args {
        match arg.as_str() {
            "--json" => json = true,
            other if other.starts_with('-') => {
                return Err(format!(
                    "unknown lock option `{}`\n\n  usage: mx lock status NAME [--json]",
                    util::display_safe(other, false)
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
