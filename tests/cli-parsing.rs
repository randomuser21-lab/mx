mod common;

use common::*;
use std::fs;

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
        &["feedback", "report", "--feedback", "--root", "--context", "ctx"],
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
            &["feedback", "report", "--feedback", value, "--context", "ctx-v"],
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
        &["feedback", "report", "--context", "--root", "--feedback", "hello"],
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
    assert_eq!(raw.lines().count(), 7, "{raw}");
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
    let (ok, _, err) = p.run(&[
        "worker",
        "inbox",
        "reporter",
        "--since",
        "--root",
        "--json",
    ]);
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
    assert!(!p.dir.join(".mx/config.toml").exists());

    let (ok, _, err) = p.run(&["init"]);
    assert!(ok, "{err}");
    assert!(p.dir.join(".mx/config.toml").exists());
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
        assert!(err.contains("unexpected argument `extra`"), "{args:?}: {err}");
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

/// A fresh, process-unique global state home so `master` reads an isolated
/// store (same idea as `tests/master.rs`).
fn unique_state_home(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "mx-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// P2-B strict tails: `feedback path` and `master` take no positional, so an
/// extra token must be named and refused. Before this, `feedback path extra`
/// printed the path at exit 0 and `master extra` fell through to the
/// interactive screen, both pretending the invocation had been clean.
#[test]
fn feedback_path_and_master_refuse_an_extra_positional() {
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

    // `master extra`: a positional is a usage mistake, never a reason to try
    // the interactive screen.
    let (ok, _, err) = p.run(&["master", "extra"]);
    assert!(!ok, "master extra succeeded");
    assert!(err.contains("unexpected argument `extra`"), "{err}");
    assert!(err.contains("usage: mx master"), "{err}");
    assert!(!err.contains("interactive terminal"), "{err}");

    // The clean `--list` form still lists, from the same global store the
    // worker record was written to.
    let state = unique_state_home("cli-parsing-master-state");
    let tmux = [("TMUX", "/tmp/tmux-1000/default,1,0")];
    let (ok, _, err) = p.run_global(
        &["worker", "spawn", "--name", "alpha", "--task", "x"],
        &state,
        &tmux,
    );
    assert!(ok, "{err}");
    let (ok, list, err) = p.run_global(&["master", "--list"], &state, &[]);
    assert!(ok, "{err}");
    assert!(list.contains("alpha"), "master --list empty: {list:?}");
    assert!(!list.contains("interactive terminal"), "{list}");
    let _ = fs::remove_dir_all(&state);
}
