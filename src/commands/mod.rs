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

/// A cursor over one command's arguments, shared by the hand-written
/// parsers in this module (pilot: `spawn`, CLI-01a; the remaining families
/// in CLI-01b/c: capture/list/status/channel/objective/log/feedback/lock).
///
/// The cursor owns no parsing policy of its own: callers still match the
/// exact flag spellings they accept, in the order they accepted them
/// before. It centralises only what every loop repeated:
///
/// - advancing by one token (`next`), or by flag-plus-value
///   (`flag_value`) with the caller's exact `needs ...` message when the
///   value is missing;
/// - rejecting an option the caller does not implement
///   (`unknown_option`), with the offending token display-sanitised;
/// - telling an option-looking token (`looks_like_option`) from a
///   positional.
///
/// Two payload rules are load-bearing and preserved here:
///
/// - `flag_value` consumes the very next token verbatim, even when it
///   starts with `-`: `--task --socket` and `--task --help` keep their
///   payload (the `lifecycle` tests pin `--root`/`--socket` inside a
///   task). A value is never re-scanned for flags or globals.
/// - `rest`/`take_rest` hand back the remainder verbatim, with no
///   option scanning at all, for the free-tail commands (`send`,
///   `broadcast` and friends) whose tail is payload by position. A
///   caller that wants that semantics stops calling `next` and takes
///   the rest instead; it must not scan past the payload boundary.
///
/// `--flag=value` is deliberately not split: `next` returns the token
/// verbatim, `looks_like_option` sees the leading `-`, and a caller
/// matching exact flag names rejects it through `unknown_option`
/// exactly as the pre-helper `spawn` loops did. Splitting `=` forms
/// is CLI-03's decision, not this pilot's.
pub(crate) struct ArgCursor<'a> {
    args: &'a [String],
    pos: usize,
}

impl<'a> ArgCursor<'a> {
    pub(crate) fn new(args: &'a [String]) -> Self {
        Self { args, pos: 0 }
    }

    /// The next token, consuming it. `None` at the end of the arguments.
    pub(crate) fn next(&mut self) -> Option<&'a str> {
        let arg = self.args.get(self.pos)?;
        self.pos += 1;
        Some(arg.as_str())
    }

    /// The next token without consuming it. Used by parsers that must
    /// name a second positional before deciding anything about the
    /// first (`objective show`/`rm` peek for the extra argument).
    pub(crate) fn peek(&self) -> Option<&'a str> {
        self.args.get(self.pos).map(String::as_str)
    }

    /// The value of the flag just consumed by `next`: the following
    /// token, verbatim (see the type docs on payload values). `needs`
    /// is the caller's exact missing-value message, returned unchanged
    /// when there is no following token.
    pub(crate) fn flag_value(&mut self, needs: &str) -> Result<&'a String, String> {
        let value = self.args.get(self.pos).ok_or_else(|| needs.to_string())?;
        self.pos += 1;
        Ok(value)
    }

    /// Every token not yet consumed, verbatim and unscanned. Group
    /// commands (`objective`/`feedback`/`lock`) take this as their tail
    /// after consuming the subcommand, and hand it to the sub-parser.
    pub(crate) fn rest(&self) -> &'a [String] {
        &self.args[self.pos..]
    }

    /// [`Self::rest`], consuming the remainder so a later `next`
    /// answers `None`. `lock acquire` takes the command after `--`
    /// this way.
    pub(crate) fn take_rest(&mut self) -> &'a [String] {
        let rest = self.rest();
        self.pos = self.args.len();
        rest
    }

    /// Whether `arg` reads as an option rather than a positional: the
    /// historical spawn-loop test, a leading `-` (so a bare `-` and
    /// `--flag=value` count too, and exact-match callers reject the
    /// latter as unknown).
    pub(crate) fn looks_like_option(arg: &str) -> bool {
        arg.starts_with('-')
    }
}

/// The shared unknown-option refusal: the `unknown <command> option`
/// line naming `arg`, followed by `hint` (the usage or `--help` pointer the
/// command already printed), with `arg` display-sanitised so a crafted
/// flag cannot forge terminal lines. Callers whose rejection carries
/// more than the generic refusal (spawn's not-yet-implemented flags)
/// keep their exact strings and do not route through here.
pub(crate) fn unknown_option(command: &str, arg: &str, hint: &str) -> String {
    format!(
        "unknown {command} option `{}`\n\n  {hint}",
        crate::util::display_safe(arg, false)
    )
}

/// `did you mean` for a group subcommand (`mx objective lst`), read from the
/// command table so every group suggests from its own vocabulary.
pub(crate) fn subcommand_suggestion(group: &str, sub: &str) -> String {
    crate::util::did_you_mean(sub, &crate::cli::surface::group_spellings(group)).map_or_else(
        String::new,
        |best| format!("\n\n  did you mean `mx {group} {best}`?"),
    )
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
/// `commands/status.rs`: capture and status ask this question inside
/// match guards / the positional scan, where `?` cannot propagate
/// without changing the refusal text. CLI-01b/c migrated those parsers
/// to `ArgCursor` but deliberately kept this boolean form, so a listing
/// failure still reads as "unnamed" - the option-looking argument is
/// rejected as an option, and the command's own registry lookup right
/// after reports the real listing error. The refusal decision is
/// unchanged; switching these callers to `named_in_result` would be a
/// diagnostic change, not a migration.
fn named_in(listed: &mut Option<Vec<Worker>>, root: &Path, arg: &str) -> bool {
    named_in_result(listed, root, arg).unwrap_or(false)
}

#[cfg(test)]
mod cli_tests {
    use super::status::{submit_ok_value, STATUS_USAGE};
    use super::*;
    use crate::cli::unimplemented_worker_hint;
    use crate::help::{flag_page, page_for};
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
            (&["help", "worker", "spawn"], "--harness, -H HARNESS"),
            (&["init", "--help"], "config.toml.invalid"),
            (&["restore", "--help"], "restore_on_start"),
            (&["mcp", "--help"], "spawn_worker"),
            (&["orchestrator-skill", "--help"], "--checklist"),
        ];
        for (args, needle) in cases {
            let args = strings(args);
            let page = if args.first().map(String::as_str) == Some("help") {
                page_for(&args[1..]).unwrap_or_else(|e| panic!("{args:?} was refused: {e}"))
            } else {
                flag_page(&args)
                    .unwrap_or_else(|e| panic!("{args:?} was refused: {e}"))
                    .unwrap_or_else(|| panic!("{args:?} was not answered"))
            };
            assert!(page.contains(needle), "{args:?} lacks {needle}:\n{page}");
        }
    }

    #[test]
    fn help_flags_answer_before_free_text_and_never_inside_it() {
        // `--help` is a query anywhere before the first free-text argument, so
        // it is never typed into a pane and never rejected as an unknown
        // option (`mx worker list --json --help`).
        for args in [
            strings(&["worker", "list", "--json", "--help"]),
            strings(&["worker", "send", "reviewer", "--help"]),
            strings(&["worker", "capture", "reviewer", "-h"]),
            strings(&["worker", "spawn", "--name", "x", "--help"]),
        ] {
            assert!(
                matches!(flag_page(&args), Ok(Some(_))),
                "{args:?} did not answer with a page",
            );
        }
        // Inside a flag value or a message it is payload text.
        for args in [
            strings(&["worker", "spawn", "--name", "x", "--task", "fix --help"]),
            strings(&["worker", "spawn", "--task", "--help"]),
            strings(&["worker", "send", "reviewer", "fix --help"]),
            strings(&["worker", "broadcast", "--objective", "g", "hi --help"]),
        ] {
            assert_eq!(flag_page(&args), Ok(None), "{args:?} was hijacked");
        }
    }

    #[test]
    fn undocumented_capabilities_name_themselves_as_missing() {
        // inbox and log graduated from gap notes to real subcommands; the
        // remaining gaps still name themselves.
        assert!(unimplemented_worker_hint("purge").contains("not implemented"));
        assert!(unimplemented_worker_hint("log").is_empty());
        assert!(unimplemented_worker_hint("inbox").is_empty());
        // Guesses from the tool vocabulary name the real verb.
        assert!(unimplemented_worker_hint("stop").contains("mx worker kill"));
        assert!(unimplemented_worker_hint("logs").contains("mx worker capture"));
        assert!(unimplemented_worker_hint("result").contains("mx worker submit-result"));
        assert!(unimplemented_worker_hint("show").contains("mx worker status"));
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
            incarnation: "".into(),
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

    /// CLI-01a: a missing flag value surfaces the caller's exact
    /// `needs ...` wording, unchanged - the cursor invents no message
    /// of its own, so each spawn flag keeps the text it printed before.
    #[test]
    fn arg_cursor_returns_the_callers_missing_value_message() {
        let args = strings(&["--name"]);
        let mut cursor = ArgCursor::new(&args);
        assert_eq!(cursor.next(), Some("--name"));
        assert_eq!(cursor.peek(), None);
        let err = cursor.flag_value("--name needs a value").unwrap_err();
        assert_eq!(err, "--name needs a value");

        let args = strings(&["--mx-tools"]);
        let mut cursor = ArgCursor::new(&args);
        assert_eq!(cursor.next(), Some("--mx-tools"));
        let err = cursor
            .flag_value("--mx-tools needs `all`, `parent-only`, `none` or a list")
            .unwrap_err();
        assert_eq!(err, "--mx-tools needs `all`, `parent-only`, `none` or a list");
    }

    /// CLI-01a: the token after a value flag is its value verbatim, even
    /// when it looks like a flag or a `--help` query - payload positions
    /// are never re-scanned (the lifecycle tests pin `--root`/`--socket`
    /// inside a spawn task at the command level).
    #[test]
    fn arg_cursor_takes_a_flag_shaped_value_verbatim() {
        let args = strings(&["--task", "--socket", "--approve"]);
        let mut cursor = ArgCursor::new(&args);
        assert_eq!(cursor.next(), Some("--task"));
        assert_eq!(
            cursor.flag_value("--task needs a value").unwrap().as_str(),
            "--socket"
        );
        // Consumption resumes after the value: `--approve` is the next
        // token the caller matches, not part of the payload.
        assert_eq!(cursor.next(), Some("--approve"));
        assert_eq!(cursor.next(), None);

        let args = strings(&["--task", "--help"]);
        let mut cursor = ArgCursor::new(&args);
        assert_eq!(cursor.next(), Some("--task"));
        assert_eq!(
            cursor.flag_value("--task needs a value").unwrap().as_str(),
            "--help"
        );
        assert_eq!(cursor.next(), None);
    }

    /// CLI-01a: `rest`/`take_rest` are the free tail - every remaining
    /// token verbatim, unscanned - and `--flag=value` is not split
    /// anywhere in the cursor: the token stays whole (and option-like),
    /// so exact-match callers reject it as unknown as they did before.
    #[test]
    fn arg_cursor_rest_is_the_unscanned_tail_and_eq_forms_stay_whole() {
        let args = strings(&["send", "--help", "--name=x", "fix --help"]);
        let mut cursor = ArgCursor::new(&args);
        assert_eq!(cursor.next(), Some("send"));
        assert_eq!(cursor.peek(), Some("--help"));
        let tail = strings(&["--help", "--name=x", "fix --help"]);
        assert_eq!(cursor.rest(), tail.as_slice());
        assert_eq!(cursor.take_rest(), tail.as_slice());
        assert_eq!(cursor.next(), None);
        assert!(cursor.rest().is_empty());

        assert!(ArgCursor::looks_like_option("--name=x"));
        assert!(ArgCursor::looks_like_option("--help"));
        assert!(ArgCursor::looks_like_option("-"));
        assert!(!ArgCursor::looks_like_option("fix --help"));
        assert!(!ArgCursor::looks_like_option(""));
    }

    /// CLI-01a: the shared unknown-option refusal reproduces each spawn
    /// family's generic wording byte for byte, and sanitises the token
    /// it names. The not-yet-implemented spawn flags (`--brief` and
    /// friends) keep their own strings in `spawn.rs` and are covered by
    /// the command-level suites, not by this helper.
    #[test]
    fn unknown_option_keeps_each_callers_wording_and_sanitises() {
        assert_eq!(
            unknown_option(
                "spawn",
                "--wat",
                "run `mx worker spawn --help` for the options mx accepts",
            ),
            "unknown spawn option `--wat`\n\n  run `mx worker spawn --help` for the options mx accepts"
        );
        assert_eq!(
            unknown_option("approve", "--wat", "usage: mx worker approve NAME"),
            "unknown approve option `--wat`\n\n  usage: mx worker approve NAME"
        );
        assert_eq!(
            unknown_option("deny", "--wat", "usage: mx worker deny NAME [REASON]"),
            "unknown deny option `--wat`\n\n  usage: mx worker deny NAME [REASON]"
        );
        assert_eq!(
            unknown_option(
                "spawn-team",
                "--wat",
                "usage: mx worker spawn-team --file SPEC.json [--open] [--max-in-flight N] [--memory-budget MB] [--stream-timeout SECS]\n  run `mx worker spawn-team --help` for the spec shape",
            ),
            "unknown spawn-team option `--wat`\n\n  usage: mx worker spawn-team --file SPEC.json [--open] [--max-in-flight N] [--memory-budget MB] [--stream-timeout SECS]\n  run `mx worker spawn-team --help` for the spec shape"
        );
        // A crafted flag cannot forge a second terminal line: the
        // newline is flattened by display_safe, exactly as the
        // pre-helper format! calls rendered it.
        assert_eq!(
            unknown_option("spawn", "--wat\nforged", "hint"),
            "unknown spawn option `--wat forged`\n\n  hint"
        );
    }
}
