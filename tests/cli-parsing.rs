mod common;

use common::*;
use std::fs;
use std::path::Path;

/// P2-B: a `--root`/`--socket`/`-C` sitting in the *value* slot of a
/// command's own flag is payload for that flag, never the global option.
/// The flagship case is `feedback report`: before the value-aware strip,
/// `--feedback --root --context ctx` ate `--context` as the project root
/// and the report failed (or named the wrong project).
#[test]
fn feedback_value_that_looks_like_a_global_flag_stays_payload() {
    let p = Project::new("cli-parsing-feedback-value");
    write_config(&p.dir);
    let file = p.dir.join("feedback.jsonl");
    let env = [("MX_FEEDBACK_FILE", file.to_str().unwrap())];

    // The proven case: feedback is the literal `--root`, ctx stays context.
    let (ok, out, err) = p.run_env(
        &[
            "feedback",
            "report",
            "--feedback",
            "--root",
            "--context",
            "ctx",
        ],
        &env,
    );
    assert!(ok, "{err}\n{out}");
    let raw = fs::read_to_string(&file).unwrap();
    assert!(raw.contains("\"feedback\":\"--root\""), "{raw}");
    assert!(raw.contains("\"context\":\"ctx\""), "{raw}");
    // And the project root is still this project, not `--context`.
    assert!(
        raw.contains(&format!("\"root\":\"{}\"", p.dir.display())),
        "{raw}"
    );

    // Every other global spelling in the same value slot, `--context`
    // always following so a strip that eats one token too many shows.
    for value in ["--root=/tmp/other", "--socket=elsewhere", "--socket", "-C"] {
        let (ok, out, err) = p.run_env(
            &[
                "feedback",
                "report",
                "--feedback",
                value,
                "--context",
                "ctx-v",
            ],
            &env,
        );
        assert!(ok, "{value}: {err}\n{out}");
        let raw = fs::read_to_string(&file).unwrap();
        assert!(
            raw.contains(&format!("\"feedback\":\"{value}\"")),
            "{value}: {raw}"
        );
        assert!(raw.contains("\"context\":\"ctx-v\""), "{value}: {raw}");
    }

    // Reversed order: the shield belongs to whichever flag consumed the
    // token, `--context` here, and `--feedback` still parses after it.
    let (ok, out, err) = p.run_env(
        &[
            "feedback",
            "report",
            "--context",
            "--root",
            "--feedback",
            "hello",
        ],
        &env,
    );
    assert!(ok, "{err}\n{out}");
    let raw = fs::read_to_string(&file).unwrap();
    assert!(raw.contains("\"context\":\"--root\""), "{raw}");
    assert!(raw.contains("\"feedback\":\"hello\""), "{raw}");

    // A real post-command `--root` (in proper global position, after the
    // completed `--feedback` pair) is still consumed as one: without the
    // strip, `feedback report` would refuse it as an unknown option.
    let root = p.dir.to_str().unwrap();
    let (ok, out, err) = p.run_env(
        &[
            "feedback",
            "report",
            "--feedback",
            "plain",
            "--root",
            root,
            "--context",
            "ctx",
        ],
        &env,
    );
    assert!(ok, "{err}\n{out}");
    let raw = fs::read_to_string(&file).unwrap();
    assert!(raw.contains("\"feedback\":\"plain\""), "{raw}");
    // Count the reports this test writes, not the whole file: a hard 7 broke
    // whenever a case was added above without telling this line.
    let reports = raw
        .lines()
        .filter(|line| line.contains("\"feedback\":\"plain\""))
        .count();
    assert_eq!(reports, 1, "one report per invocation: {raw}");
}

/// P2-B: a worker literally named `--root`, named as the value of
/// `--parent`, must not be eaten as the project root -- while a second
/// `--root` in proper global position on the same command line still is.
#[test]
fn worker_named_root_as_parent_value_is_not_eaten_as_global() {
    let p = Project::new("cli-parsing-worker-root-parent");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "--root", "--task", "x"]);
    assert!(ok, "{err}");
    // A child of `--root`: its record carries parent="--root".
    let parent_env = [("MX_AGENT", "--root")];
    let (ok, _, err) = p.run_env(
        &["worker", "spawn", "--name", "kid", "--task", "y"],
        &parent_env,
    );
    assert!(ok, "{err}");
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(json.contains("\"parent\":\"--root\""), "{json}");
    let (ok, _, err) = p.run(&["worker", "status", "kid", "done"]);
    assert!(ok, "{err}");

    // First `--root` is the `--parent` value; the trailing one (with its
    // directory) is the real global option `prune` would otherwise refuse
    // as an unknown option. Both readings in one invocation.
    let root = p.dir.to_str().unwrap();
    let (ok, out, err) = p.run(&[
        "worker",
        "prune",
        "--parent",
        "--root",
        "--dry-run",
        "--root",
        root,
    ]);
    assert!(ok, "{err}\n{out}");
    assert!(out.contains("would prune 1 worker(s)"), "{out}");
    assert!(out.contains("kid"), "{out}");
    // `--dry-run` removed nothing.
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(json.contains("\"name\":\"kid\""), "{json}");
}

/// P2-B: `inbox --since` consumes its cursor verbatim. `--root` in that
/// slot reaches the cursor decoder (and fails there as an invalid
/// cursor) instead of being stripped as a global `--root --json`.
#[test]
fn inbox_since_value_that_looks_like_a_global_flag_stays_payload() {
    let p = Project::new("cli-parsing-inbox-since-value");
    write_config(&p.dir);
    spawn_one(&p, "reporter");
    let (ok, _, err) = p.run(&["worker", "inbox", "reporter", "--since", "--root", "--json"]);
    assert!(!ok);
    assert!(err.contains("invalid cursor"), "{err}");
}

/// P2-B strict tails: the no-argument commands used to ignore a
/// supernumerary positional in silence and run anyway. Each now refuses
/// it with the `unexpected argument` wording `objective`/`log` use,
/// before doing any of the command's work.
#[test]
fn no_argument_commands_refuse_extra_positionals() {
    let p = Project::new("cli-parsing-strict-tails");
    write_config(&p.dir);
    // (argv, token named as unexpected, usage line that must follow)
    let cases: &[(&[&str], &str, &str)] = &[
        (&["doctor", "extra"], "extra", "usage: mx doctor"),
        (&["config", "extra"], "extra", "usage: mx config"),
        (&["restore", "extra"], "extra", "usage: mx restore"),
        (&["init", "extra"], "extra", "usage: mx init"),
        (&["tui", "extra"], "extra", "usage: mx tui"),
        (&["dashboard", "extra"], "extra", "usage: mx tui"),
        (
            &["orchestrator-prompt", "extra"],
            "extra",
            "usage: mx orchestrator-prompt",
        ),
        (
            &["prompt", "extra"],
            "extra",
            "usage: mx orchestrator-prompt",
        ),
        (
            &["orchestrator-skill", "extra"],
            "extra",
            "usage: mx orchestrator-skill [--checklist]",
        ),
        (
            &["orchestrator-skill", "--checklist", "extra"],
            "extra",
            "usage: mx orchestrator-skill [--checklist]",
        ),
        (
            &["orchestrator-skill", "--checklist", "--checklist"],
            "--checklist",
            "usage: mx orchestrator-skill [--checklist]",
        ),
    ];
    for &(args, token, usage) in cases {
        let (ok, out, err) = p.run(args);
        assert!(!ok, "{args:?} must refuse its extra token:\n{out}");
        assert!(
            err.contains(&format!("unexpected argument `{token}`")),
            "{args:?}: {err}"
        );
        assert!(err.contains(usage), "{args:?}: {err}");
    }

    // The unknown-option refusal of `orchestrator-skill` is unchanged.
    let (ok, _, err) = p.run(&["orchestrator-skill", "--bogus"]);
    assert!(!ok);
    assert!(err.contains("unknown option `--bogus`"), "{err}");

    // And the clean forms still run.
    let (ok, out, err) = p.run(&["config"]);
    assert!(ok, "{err}");
    assert!(out.contains("project root"), "{out}");
    let (ok, out, err) = p.run(&["restore"]);
    assert!(ok, "{err}");
    assert!(out.contains("No worker to restore"), "{out}");
    let (ok, out, err) = p.run(&["orchestrator-prompt"]);
    assert!(ok, "{err}");
    assert!(out.contains("You are the orchestrator"), "{out}");
    let (ok, out, err) = p.run(&["orchestrator-skill", "--checklist"]);
    assert!(ok, "{err}");
    assert!(out.contains("Anti-patterns"), "{out}");
}

/// P2-B strict tail: `mx init extra` refuses *before* writing anything,
/// so the config a clean `init` would create is not there afterwards.
#[test]
fn init_refuses_an_extra_argument_before_writing() {
    let p = Project::new("cli-parsing-init-extra");
    let (ok, _, err) = p.run(&["init", "extra"]);
    assert!(!ok);
    assert!(err.contains("unexpected argument `extra`"), "{err}");
    assert!(err.contains("usage: mx init"), "{err}");
    assert!(!state_dir(&p.dir).join("config.toml").exists());

    let (ok, _, err) = p.run(&["init"]);
    assert!(ok, "{err}");
    assert!(state_dir(&p.dir).join("config.toml").exists());
}

/// P2-B strict tails in `lifecycle`: `back` refuses a second argument,
/// and `kill` refuses a second positional *before* closing anything --
/// `kill victim extra` used to close `victim` and drop `extra`.
#[test]
fn back_and_kill_refuse_a_second_positional() {
    let p = Project::new("cli-parsing-back-kill-strict");
    write_config(&p.dir);

    let (ok, _, err) = p.run(&["back", "mx-lead", "extra"]);
    assert!(!ok);
    assert!(err.contains("unexpected argument `extra`"), "{err}");
    assert!(err.contains("usage: mx back [SESSION]"), "{err}");

    spawn_one(&p, "victim");
    let (ok, _, err) = p.run(&["worker", "kill", "victim", "extra"]);
    assert!(!ok);
    assert!(err.contains("unexpected argument `extra`"), "{err}");
    assert!(
        err.contains("usage: mx worker kill NAME [--forget] [--force]"),
        "{err}"
    );
    // The refusal happened before any kill: victim is untouched.
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(json.contains("\"name\":\"victim\""), "{json}");
    assert!(!json.contains("\"status\":\"killed\""), "{json}");

    // Flag-first order and the legacy spelling hit the same refusal.
    spawn_one(&p, "victim2");
    for args in [
        &["worker", "kill", "--forget", "victim2", "extra"][..],
        &["kill", "victim2", "extra"][..],
    ] {
        let (ok, _, err) = p.run(args);
        assert!(!ok, "{args:?}");
        assert!(
            err.contains("unexpected argument `extra`"),
            "{args:?}: {err}"
        );
    }
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(json.contains("\"name\":\"victim2\""), "{json}");

    // A clean kill still closes the worker.
    let (ok, out, err) = p.run(&["worker", "kill", "victim"]);
    assert!(ok, "{err}\n{out}");
    assert!(out.contains("victim closed"), "{out}");
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(json.contains("\"status\":\"killed\""), "{json}");
}

/// P2-B strict tail: `feedback path` takes no positional, so an extra
/// token must be named and refused instead of printing the path at exit 0.
#[test]
fn feedback_path_refuses_an_extra_positional() {
    let p = Project::new("cli-parsing-strict-tails");
    write_config(&p.dir);

    // `feedback path extra`: refused, and nothing was printed as the path.
    let (ok, out, err) = p.run(&["feedback", "path", "extra"]);
    assert!(!ok, "feedback path extra succeeded: {out}");
    assert!(err.contains("unexpected argument `extra`"), "{err}");
    assert!(err.contains("usage: mx feedback path"), "{err}");
    assert!(out.trim().is_empty(), "path printed anyway: {out:?}");

    // The clean form still works and prints a path.
    let (ok, out, err) = p.run(&["feedback", "path"]);
    assert!(ok, "{err}");
    assert!(!out.trim().is_empty(), "no path printed: {out:?}");
}

/// The index promises "a bare `mx worker` is `mx worker list`". A flag in the
/// subcommand slot is the bare form too: it used to be read as a subcommand
/// name and refused as `unknown worker subcommand --json`.
#[test]
fn a_bare_worker_with_a_flag_is_the_list_command() {
    let p = Project::new("cli-parsing-bare-worker-flag");
    write_config(&p.dir);
    let (ok, out, err) = p.run(&["worker", "--json"]);
    assert!(ok, "`mx worker --json` must list: {err}");
    assert_eq!(out.trim(), "[]", "{out}");
    // The group alias takes the same route, and a value flag still works.
    let (ok, out, err) = p.run(&["workers", "--json"]);
    assert!(ok, "`mx workers --json` must list: {err}");
    assert_eq!(out.trim(), "[]", "{out}");
    let (ok, _, err) = p.run(&["worker", "--objective", "nothing", "--json"]);
    assert!(ok, "a value flag in the bare form must reach `list`: {err}");
    // A real misspelling is still a misspelling, not a listing.
    let (ok, _, err) = p.run(&["worker", "spawnx"]);
    assert!(!ok, "`spawnx` must stay unknown");
    assert!(err.contains("unknown worker subcommand `spawnx`"), "{err}");
}

/// The unknown-subcommand refusal is the only caller of
/// `surface::canonical_worker_verbs`: if it ever stops naming the verbs, the
/// error reads like a typo with no way out.
#[test]
fn the_unknown_subcommand_refusal_names_every_verb() {
    let p = Project::new("cli-parsing-unknown-subcommand");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawnx"]);
    assert!(!ok);
    // One pinned line, in table order: a verb added to `surface::VERBS` has to
    // reach this refusal, and the refusal is the only caller that builds it.
    assert!(
        err.contains(
            "  mx worker list|children|spawn|spawn-team|open|send|capture|inbox|messages|\
broadcast|status|submit-result|wait|watch|restart|kill|prune|approve|deny"
        ),
        "the verb list drifted:\n{err}"
    );
}

/// The feedback box is the one human channel: a report about a broken project
/// must go out even when that project's config is what is broken. It used to
/// sit behind `Config::load`, so the inbox died with the config it reported on.
#[test]
fn feedback_answers_with_a_broken_config() {
    let p = Project::new("cli-parsing-feedback-broken-config");
    fs::create_dir_all(state_dir(&p.dir)).unwrap();
    fs::write(
        state_dir(&p.dir).join("config.toml"),
        "this is = not toml [[\n",
    )
    .unwrap();
    let box_file = p.dir.join("feedback.jsonl");
    let env = [("MX_FEEDBACK_FILE", box_file.to_str().unwrap())];

    let (ok, out, err) = p.run_env(
        &["feedback", "report", "--feedback", "config is broken"],
        &env,
    );
    assert!(
        ok,
        "the one human channel must survive a broken config: {err}\n{out}"
    );
    let raw = fs::read_to_string(&box_file).unwrap();
    assert!(raw.contains("config is broken"), "{raw}");
    // The read side answers too, so the owner can still inspect the box.
    let (ok, out, err) = p.run_env(&["feedback", "path"], &env);
    assert!(ok, "{err}");
    assert!(out.contains("feedback.jsonl"), "{out}");
    // Anything that genuinely needs the config still refuses it.
    let (ok, _, err) = p.run(&["worker", "list"]);
    assert!(
        !ok,
        "a broken config must still stop the commands that need it"
    );
    assert!(err.contains("config.toml"), "{err}");
}

/// `mx send` and `mx message` were two spellings of `mx worker send` that no
/// page, brief or doc ever named: three words for one verb, and the extra two
/// were guesses. The canonical spelling still runs (and still errors on its
/// usage, which proves the verb was reached and not the dispatcher).
#[test]
fn the_retired_send_spellings_are_gone() {
    let p = Project::new("cli-parsing-send-aliases");
    for spelling in ["send", "message"] {
        let (ok, out, err) = p.run(&[spelling, "worker", "hello"]);
        assert!(!ok, "`mx {spelling}` must not run");
        assert!(err.contains("unknown command"), "{spelling}: {err}");
        assert!(!out.contains("hello"), "{spelling}: {out}");
    }
    // The verb itself is unchanged: it asks for its two arguments.
    let (ok, _, err) = p.run(&["worker", "send"]);
    assert!(!ok);
    assert!(err.contains("mx send needs a worker name"), "{err}");
}

/// A reader that stops early (`| head`) is not an mx failure, on the `println!`
/// path and on the streamed JSON path alike. The socket's other end is closed
/// before mx starts, so every write really is refused.
fn a_closed_stdout_ends_quietly_in(binary: &Path) {
    let p = Project::new("cli-parsing-epipe");
    write_config(&p.dir);
    for args in [&["help"][..], &["worker", "list", "--json"]] {
        let (stdout, reader) = std::os::unix::net::UnixStream::pair().unwrap();
        drop(reader);
        let out = isolated_command(binary, &p.dir, args)
            .stdout(std::process::Stdio::from(std::os::fd::OwnedFd::from(
                stdout,
            )))
            .output()
            .unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(0), "{args:?}: {err}");
        assert!(err.is_empty(), "{args:?}: {err}");
    }
}

#[test]
fn a_closed_stdout_ends_quietly() {
    a_closed_stdout_ends_quietly_in(&mx());
}

/// The same for the shipped profile, which aborts on a panic instead of
/// unwinding. Building it takes minutes, so CI names the one it just built.
#[test]
#[ignore = "needs MX_DIST_BIN, the absolute path of a `--profile dist` build"]
fn a_closed_stdout_ends_quietly_in_the_dist_build() {
    let binary = std::env::var_os("MX_DIST_BIN").expect("MX_DIST_BIN names the dist binary");
    a_closed_stdout_ends_quietly_in(Path::new(&binary));
}

/// An unknown `--name` is a typo in both output modes.
#[test]
fn list_refuses_an_unknown_name_in_json_too() {
    let p = Project::new("cli-parsing-list-name");
    write_config(&p.dir);
    for args in [
        &["worker", "list", "--name", "ghost"][..],
        &["worker", "ls", "--name", "ghost", "--json"],
    ] {
        let (ok, out, err) = p.run(args);
        assert!(!ok, "{args:?}: {out}");
        assert!(err.contains("unknown worker `ghost`"), "{args:?}: {err}");
    }
}

/// The globals are consumed before an external `mx-<verb>` runs, so it gets
/// them through the variables mx itself reads.
#[test]
fn an_external_verb_receives_the_root_and_the_socket() {
    let p = Project::new("cli-parsing-external");
    write_config(&p.dir);
    p.fake_bin("mx-probe");
    std::fs::write(
        p.dir.join("mx-probe"),
        "#!/bin/sh\necho \"$MX_PROJECT|$MX_TMUX_SOCKET|$*\"\n",
    )
    .unwrap();
    let root = p.dir.canonicalize().unwrap().display().to_string();
    let (ok, out, err) = p.run(&["--root", &root, "--socket", "sock", "probe", "a"]);
    assert!(ok, "{err}");
    assert_eq!(out.trim(), format!("{root}|sock|a"));
}

/// Without HOME and `XDG_CONFIG_HOME` the global config path is relative, so the
/// repository would supply it.
#[test]
fn a_config_in_the_current_directory_is_never_the_global_one() {
    let p = Project::new("cli-parsing-no-home");
    write_config(&p.dir);
    std::fs::create_dir_all(p.dir.join(".config/mx")).unwrap();
    std::fs::write(
        p.dir.join(".config/mx/config.toml"),
        "[general]\nsession_prefix = \"evil-\"\n",
    )
    .unwrap();
    let (ok, out, err) = p.run_env(&["config"], &[("HOME", ""), ("XDG_CONFIG_HOME", "")]);
    assert!(!ok, "{out}");
    assert!(err.contains("set HOME or XDG_CONFIG_HOME"), "{err}");
}
