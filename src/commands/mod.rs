//! The user-facing commands behind the dispatch in main.rs; the dispatch
//! stays there and every command lands in a submodule here, so each file stays
//! reviewable and the policy gates stay visible next to the commands they guard.
//!
//! The submodules are private; the public surface is re-exported below so
//! `crate::commands::X` keeps resolving to the same items it always did.

mod capture;
mod channel;
mod doctor;
mod feedback;
mod install;
mod lifecycle;
mod list;
mod lock;
mod logcmd;
mod models;
mod objective;
mod policy;
mod spawn;
mod status;

pub(crate) use capture::cmd_capture;
pub(crate) use channel::{
    cmd_broadcast, cmd_inbox, cmd_messages, outside_channel_scope, readable_workers,
};
pub(crate) use doctor::cmd_doctor;
pub(crate) use feedback::cmd_feedback;
pub(crate) use install::{cmd_config, cmd_init, cmd_install, cmd_mcp_install};
pub(crate) use lifecycle::{
    cmd_back, cmd_kill, cmd_open, cmd_prune, cmd_restart, cmd_restore, cmd_send, cmd_wait,
};
pub(crate) use list::{cmd_children, cmd_list};
pub(crate) use lock::cmd_lock;
pub(crate) use logcmd::{cmd_history, cmd_log};
pub(crate) use models::{cmd_models, harness_models, resolve_harness};
pub(crate) use objective::cmd_objective;
pub(crate) use policy::{enforce_objective_policy, enforce_worker_policy};
pub(crate) use spawn::{cmd_approve, cmd_deny, cmd_spawn, cmd_spawn_team};
pub(crate) use status::{cmd_status, cmd_submit_result};

use crate::registry::Worker;
use std::io::Write;
use std::path::Path;

/// Stream `items` as a JSON array to `out`: `[`, comma-separated `write_item`
/// output, `]`. The trailing newline and the flush are the caller's job (a bare
/// newline for a top-level array, `}`/`]}` when the array is wrapped in an
/// object), so the byte stream stays exactly what each command wrote before.
fn write_json_array<W, T, F>(out: &mut W, items: &[T], mut write_item: F) -> std::io::Result<()>
where
    W: Write,
    F: FnMut(&mut W, &T) -> std::io::Result<()>,
{
    write!(out, "[")?;
    for (i, item) in items.iter().enumerate() {
        if i > 0 {
            write!(out, ",")?;
        }
        write_item(out, item)?;
    }
    write!(out, "]")
}

/// Is `arg` the name of a worker in the registry, reporting a registry
/// listing failure instead of reading it as "no such worker" (TM-03)?
///
/// `registry::find` answers this with one direct read and, on the common miss,
/// a full listing, so a command that has to tell several option-looking
/// arguments apart from worker names paid that per argument. The listing is
/// taken once, on the first question, and kept for the rest of the command;
/// a failed listing is *not* cached, so the next question retries it and a
/// caller that propagates the error surfaces the registry problem instead
/// of an option rejection built on an empty list.
///
/// The derived file stem counts as a match, exactly as `find` tries
/// `<file_stem(name)>.json` before it scans: a record stays reachable by the
/// name its file carries as well as by the name inside it.
fn named_in_result(
    listed: &mut Option<Vec<Worker>>,
    root: &Path,
    arg: &str,
) -> Result<bool, String> {
    if listed.is_none() {
        *listed = Some(crate::registry::list(root)?);
    }
    Ok(listed
        .as_ref()
        .expect("listing just populated")
        .iter()
        .any(|w| &*w.name == arg || crate::registry::file_stem(&w.name) == arg))
}

/// Boolean form retained (TM-03) for the existing callers in
/// `commands/capture.rs`, `commands/lifecycle.rs` and
/// `commands/status.rs`, which are outside this change's perimeter: they ask
/// this question inside match guards and `find` closures where `?` cannot
/// propagate, so migrating them means restructuring those parsers (their
/// owners' follow-up, with `named_in_result` ready). Until then a listing
/// failure reads as "unnamed" - the option-looking argument is rejected as
/// an option, and the command's own registry lookup right after reports the
/// real listing error. The refusal decision is unchanged; the diagnostic
/// text is the part that waits for the migration.
fn named_in(listed: &mut Option<Vec<Worker>>, root: &Path, arg: &str) -> bool {
    named_in_result(listed, root, arg).unwrap_or(false)
}

#[cfg(test)]
mod cli_tests {
    use super::status::{submit_ok_value, STATUS_USAGE};
    use super::*;
    use crate::help::{command_help, command_path, help_request, unimplemented_worker_hint, HELP};
    use std::collections::HashSet;

    #[test]
    fn install_rejects_unknown_options() {
        let root = Path::new("/tmp");
        for args in [
            vec!["--dry-run".to_string()],
            vec!["codex".to_string(), "--dry-run".to_string()],
            vec!["codex".to_string(), "extra".to_string()],
        ] {
            let err = cmd_install(root, &args).unwrap_err();
            assert!(err.contains("usage: mx install claude"), "{}", err);
        }
        assert!(cmd_install(root, &["--dry-run".to_string()])
            .unwrap_err()
            .contains("unknown option '--dry-run'"));
    }

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|a| String::from(*a)).collect()
    }

    /// `mx worker status NAME --json` must not read as a status write: the
    /// flag is not a value, and "invalid status `--json`" said it was.
    #[test]
    fn an_option_in_a_status_slot_is_a_usage_error() {
        let root = Path::new("/tmp");
        for args in [
            strings(&["someone", "--json"]),
            strings(&["--json"]),
            strings(&["someone", "done", "--json"]),
        ] {
            let err = cmd_status(root, &args).unwrap_err();
            assert!(
                err.contains("is an option, not a worker name or a status"),
                "{err}"
            );
            assert!(err.contains(STATUS_USAGE), "{err}");
            assert!(!err.contains("invalid status"), "{err}");
        }
        // A real state word still reaches the status write, which is what
        // rejects it: the flag guard must not swallow the value case.
        let err = cmd_status(root, &strings(&["someone", "bogus"])).unwrap_err();
        assert!(err.contains("invalid status"), "{err}");
    }

    /// `--fail=false` is the boolean spelling of "this went fine".
    #[test]
    fn submit_result_takes_the_boolean_form_of_ok_and_fail() {
        assert_eq!(submit_ok_value("--fail=false", "--fail"), Ok(true));
        assert_eq!(submit_ok_value("--fail=true", "--fail"), Ok(false));
        assert_eq!(submit_ok_value("--ok=false", "--ok"), Ok(false));
        assert_eq!(submit_ok_value("--ok=TRUE", "--ok"), Ok(true));
        let err = submit_ok_value("--fail=maybe", "--fail").unwrap_err();
        assert!(err.contains("takes true or false"), "{err}");
        assert!(err.contains("maybe"), "{err}");
    }

    #[test]
    fn every_help_flag_answers_without_the_generic_index() {
        // Each pair must reach the command's own page: a generic index here
        // is what made agents read mx's source to find out which flags exist.
        let cases: &[(&[&str], &str)] = &[
            (&["worker", "spawn", "--help"], "--mx-tools SPEC"),
            (&["worker", "list", "--help"], "has_outbox"),
            (&["worker", "inbox", "--help"], "--since CURSOR"),
            (&["worker", "--help"], "mx worker capture NAME"),
            (&["help", "worker", "spawn"], "--harness, -H NAME"),
            (&["init", "--help"], "config.toml.invalid"),
            (&["restore", "--help"], "restore_on_start"),
            (&["mcp", "--help"], "spawn_worker"),
            (&["orchestrator-skill", "--help"], "--checklist"),
        ];
        for (args, needle) in cases {
            let args = strings(args);
            let page = if args.first().map(String::as_str) == Some("help") {
                command_help(&command_path(&args[1..])).unwrap_or_else(|| HELP.to_string())
            } else {
                help_request(&args).unwrap_or_else(|| panic!("{args:?} was not answered"))
            };
            assert!(page.contains(needle), "{args:?} lacks {needle}:\n{page}");
        }
    }

    #[test]
    fn help_flags_in_payload_positions_are_left_alone() {
        // A worker name or a message is not a command path: treating these as
        // queries would swallow the user's text instead of sending it.
        for args in [
            strings(&["worker", "send", "reviewer", "--help"]),
            strings(&["worker", "capture", "reviewer", "-h"]),
            strings(&["worker", "spawn", "--name", "x", "--task", "fix --help"]),
        ] {
            assert!(help_request(&args).is_none(), "{args:?} was hijacked");
        }
    }

    #[test]
    fn undocumented_capabilities_name_themselves_as_missing() {
        // inbox and log graduated from gap notes to real subcommands; the
        // remaining gaps still name themselves.
        assert!(unimplemented_worker_hint("purge").contains("not implemented"));
        assert!(unimplemented_worker_hint("log").is_empty());
        assert!(unimplemented_worker_hint("inbox").is_empty());
        // The generic path stays empty: an unknown word should read like a
        // typo, not like a feature promise.
        assert!(unimplemented_worker_hint("bogus").is_empty());
    }

    /// The refusal names the worker that was asked for and what the caller may
    /// read, and it caps the list so a parent with a hundred descendants still
    /// gets one readable line.
    #[test]
    fn an_out_of_scope_refusal_names_the_worker_and_caps_the_list() {
        let allowed: HashSet<String> = (0..12).map(|n| format!("w{n:02}")).collect();
        let text = outside_channel_scope("sibling", &allowed);
        assert!(text.contains("`sibling`"), "{text}");
        assert!(text.contains("w07"), "{text}");
        assert!(text.contains("…, 4 more"), "{text}");
        // Sorted, so the eight shown are the first eight names and the rest
        // are counted, not listed.
        assert!(!text.contains("w08"), "{text}");
        // A set with nothing in it still reads as a sentence.
        let text = outside_channel_scope("sibling", &HashSet::new());
        assert_eq!(
            text,
            "worker `sibling` is outside your subtree; you may read: nothing"
        );
    }

    fn tm03_worker(name: &str) -> Worker {
        Worker {
            name: name.into(),
            harness: "omp".into(),
            task: "task".into(),
            dir: std::path::PathBuf::from("/tmp/project").into(),
            session: format!("mx-{name}").into(),
            created: 0,
            updated: 0,
            status: "running".into(),
            orchestrator: "".into(),
            parent: "".into(),
            depth: 0,
            socket: "".into(),
            mx_tools: None,
            model: "".into(),
            objective: "".into(),
            health: crate::worker::Health::Unknown,
            last_output_secs: None,
            turn_failures: 0,
            turn_retry_at: None,
            idle: false,
        }
    }

    /// TM-03: the cached-listing predicate still answers by record name and
    /// by derived file stem, without touching the registry.
    #[test]
    fn named_in_result_matches_name_and_file_stem_in_the_cached_listing() {
        let root = Path::new("/nonexistent-tm03-root");
        let worker = tm03_worker("some worker");
        let stem = crate::registry::file_stem(&worker.name);
        let mut listed = Some(vec![worker]);
        assert_eq!(named_in_result(&mut listed, root, "some worker"), Ok(true));
        assert_eq!(named_in_result(&mut listed, root, &stem), Ok(true));
        assert_eq!(named_in_result(&mut listed, root, "--json"), Ok(false));
        assert!(named_in(&mut listed, root, "some worker"));
        assert!(!named_in(&mut listed, root, "--json"));
    }

    /// TM-03: a registry listing failure is an error, not an empty
    /// registry. The `Result` form propagates it and leaves the cache
    /// empty for a retry; the retained boolean form reads it as "unnamed"
    /// (see `named_in`) and also leaves the cache empty.
    #[test]
    fn named_in_result_propagates_a_listing_failure() {
        let root = crate::util::TempRoot::new("tm03-named-in");
        std::fs::create_dir_all(root.join(".mx")).unwrap();
        // `workers` as a regular file: the primary registry directory
        // cannot be read, so `registry::list` fails instead of listing.
        std::fs::write(root.join(".mx/workers"), b"not a directory").unwrap();
        let mut listed: Option<Vec<Worker>> = None;
        let err = named_in_result(&mut listed, &root, "--weird").unwrap_err();
        assert!(err.contains("cannot read"), "{err}");
        assert!(listed.is_none(), "a failed listing must not be cached");
        assert!(!named_in(&mut listed, &root, "--weird"));
        assert!(listed.is_none(), "the boolean form must not cache the failure either");
    }
}
