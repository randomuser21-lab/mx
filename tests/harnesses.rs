#![warn(unfulfilled_lint_expectations)]
// Long scenario functions are the shape of these suites: one test, one
// documented story. The length is the documentation, not a smell.
#![expect(clippy::too_many_lines)]
mod common;

// Aggressive, data-driven coverage for every built-in harness. Each harness is
// spawned, restarted (resume), restarted --fresh and installed through the real
// binary with a fake tmux on PATH, and the argv log (the contract) is asserted.
//
// The harness command is overridden to a harmless executable that exists, so
// the test never needs the real agent installed; the driver (spawn plan,
// resume flags) is chosen by harness *name* and is exercised unchanged.
// HOME/XDG/CODEX/UNHARNESSED are redirected into the temp project so a run
// leaves no residue in the real home directory; the harnesses that keep their
// login marker under XDG_CONFIG_HOME (OpenCode, freebuff via HOME) follow it.

use common::*;
use std::fs;
use std::os::unix::fs::PermissionsExt;

const FAKE_BIN: &str = "mx-fake-harness";

/// How a harness receives its task, and what a restart does with it.
#[derive(Clone, Copy)]
enum Delivery {
    /// The task rides in argv.
    Argv,
    /// The task is typed into the TUI after the pane paints.
    Keys,
}

struct Expect {
    name: &'static str,
    delivery: Delivery,
    /// A resume restart puts `--continue` in argv.
    resume_continue: bool,
    /// A resume restart delivers the task again. For Argv this means the task
    /// is re-sent (the harness cannot resume, has no saved conversation, as here
    /// for Claude, or mx cannot tell, as for `OpenCode`); for Keys it means the
    /// task is re-typed. Harnesses whose restart continues its own conversation
    /// set this false.
    retypes: bool,
}

const SPAWNABLE: &[Expect] = &[
    Expect {
        name: "claude",
        delivery: Delivery::Argv,
        resume_continue: false,
        retypes: true,
    },
    Expect {
        name: "codex",
        delivery: Delivery::Argv,
        resume_continue: false,
        retypes: true,
    },
    Expect {
        name: "pi",
        delivery: Delivery::Argv,
        resume_continue: false,
        retypes: true,
    },
    Expect {
        name: "omp",
        delivery: Delivery::Argv,
        resume_continue: true,
        retypes: false,
    },
    Expect {
        name: "freepi",
        delivery: Delivery::Keys,
        resume_continue: true,
        retypes: false,
    },
    Expect {
        name: "freebuff",
        delivery: Delivery::Keys,
        resume_continue: true,
        retypes: false,
    },
    Expect {
        name: "opencode",
        delivery: Delivery::Argv,
        resume_continue: false,
        retypes: true,
    },
    Expect {
        name: "unharnessed",
        delivery: Delivery::Argv,
        resume_continue: true,
        retypes: false,
    },
];

const ALL: &[&str] = &[
    "claude",
    "codex",
    "freebuff",
    "omp",
    "pi",
    "freepi",
    "opencode",
    "unharnessed",
];

/// A harmless executable on PATH (the temp project is prepended to PATH), so a
/// spawn succeeds without the real agent and the binary-existence check passes.
fn install_fake_bin(p: &Project) {
    let bin = p.dir.join(FAKE_BIN);
    fs::write(&bin, "#!/bin/sh\nexit 0\n").unwrap();
    let mut perms = fs::metadata(&bin).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&bin, perms).unwrap();
}

/// Redirect every home-derived path into the project so nothing is written to
/// the real home directory.
fn iso_env(p: &Project) -> Vec<(String, String)> {
    let home = p.dir.join("home");
    fs::create_dir_all(&home).unwrap();
    vec![
        ("HOME".to_string(), home.display().to_string()),
        (
            "XDG_CONFIG_HOME".to_string(),
            p.dir.join("xdg").display().to_string(),
        ),
        (
            "CODEX_HOME".to_string(),
            p.dir.join("codex-home").display().to_string(),
        ),
        (
            "UNHARNESSED_CODING_AGENT_DIR".to_string(),
            p.dir.join("unharnessed-home").display().to_string(),
        ),
    ]
}

fn run_iso(p: &Project, args: &[&str]) -> (bool, String, String) {
    let envs = iso_env(p);
    let refs: Vec<(&str, &str)> = envs.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    p.run_env(args, &refs)
}

/// Point one harness's command at the fake binary, keep every other built-in
/// field (`resume_args`, `brief_args`, prompt) and disable the multi-line brief so
/// the task stays on one logged line.
fn write_config(p: &Project, name: &str) {
    fs::create_dir_all(state_dir(&p.dir)).unwrap();
    fs::write(
        state_dir(&p.dir).join("config.toml"),
        format!(
            "[general]\ndefault_harness = \"{name}\"\nbrief = false\n\n[harnesses.{name}]\ncommand = \"{FAKE_BIN}\"\n"
        ),
    )
    .unwrap();
}

fn respawns(p: &Project) -> Vec<String> {
    respawn_commands(&p.logged())
}

/// Spawn, resume-restart, fresh-restart and (twice) install one harness through
/// the real binary, asserting the argv log each time. Split per harness into the
/// tests below so nextest runs them in parallel instead of one 47s loop.
fn check_spawnable(e: &Expect) {
    let p = Project::new(&format!("harness-{}", e.name));
    install_fake_bin(&p);
    write_config(&p, e.name);
    let task = "do the thing";

    // --- fresh spawn ---------------------------------------------------
    let (ok, _, err) = run_iso(&p, &["worker", "spawn", "--name", "w", "--task", task]);
    assert!(ok, "[{}] spawn failed: {err}", e.name);
    let cmds = respawns(&p);
    assert_eq!(cmds.len(), 1, "[{}] one spawn: {:?}", e.name, cmds);
    let spawn = &cmds[0];
    assert!(spawn.contains(FAKE_BIN), "[{}] command: {spawn}", e.name);
    assert!(
        !spawn.contains("--continue"),
        "[{}] fresh spawn: {spawn}",
        e.name
    );
    match e.delivery {
        Delivery::Argv => assert!(spawn.contains(task), "[{}] argv task: {spawn}", e.name),
        Delivery::Keys => {
            assert!(
                !spawn.contains(task),
                "[{}] keys not in argv: {spawn}",
                e.name
            );
            assert!(
                sent_texts(&p).contains(task),
                "[{}] keys typed: {}",
                e.name,
                sent_texts(&p)
            );
        }
    }

    // P0-03: Codex's sandbox must let the worker write its status report.
    let status = state_dir(&p.dir).join("status");
    assert_eq!(
        spawn.contains(&format!("--add-dir {}", status.display())),
        e.name == "codex",
        "[{}] status channel: {spawn}",
        e.name
    );

    // --- resume restart ------------------------------------------------
    let typed_before = sent_texts(&p).matches(task).count();
    let (ok, _, err) = run_iso(&p, &["worker", "restart", "w"]);
    assert!(ok, "[{}] restart failed: {err}", e.name);
    let cmds = respawns(&p);
    assert_eq!(cmds.len(), 2, "[{}] a resume respawn: {:?}", e.name, cmds);
    let resumed = cmds.last().unwrap();
    assert_eq!(
        resumed.contains("--continue"),
        e.resume_continue,
        "[{}] resume --continue: {resumed}",
        e.name
    );
    match (e.delivery, e.retypes) {
        (Delivery::Argv, false) => {
            assert!(
                !resumed.contains(task),
                "[{}] resume must not resend: {resumed}",
                e.name
            );
        }
        (Delivery::Argv, true) => {
            assert!(
                resumed.contains(task),
                "[{}] resume resends: {resumed}",
                e.name
            );
        }
        (Delivery::Keys, false) => {
            assert_eq!(
                sent_texts(&p).matches(task).count(),
                typed_before,
                "[{}] keys not retyped",
                e.name
            );
        }
        (Delivery::Keys, true) => {
            assert!(
                sent_texts(&p).matches(task).count() > typed_before,
                "[{}] keys retyped",
                e.name
            );
        }
    }

    // --- fresh restart -------------------------------------------------
    let (ok, _, err) = run_iso(&p, &["worker", "restart", "w", "--fresh"]);
    assert!(ok, "[{}] fresh restart failed: {err}", e.name);
    let cmds = respawns(&p);
    let fresh = cmds.last().unwrap();
    assert!(
        !fresh.contains("--continue"),
        "[{}] --fresh drops --continue: {fresh}",
        e.name
    );
    // A fresh restart is a brand-new conversation, so the task is delivered.
    match e.delivery {
        Delivery::Argv => assert!(
            fresh.contains(task),
            "[{}] fresh argv task: {fresh}",
            e.name
        ),
        Delivery::Keys => assert!(
            sent_texts(&p).contains(task),
            "[{}] fresh keys typed",
            e.name
        ),
    }

    // --- install is idempotent ----------------------------------------
    let (ok, out, err) = run_iso(&p, &["install", e.name]);
    assert!(ok, "[{}] install failed: {err}", e.name);
    assert!(
        !out.trim().is_empty(),
        "[{}] install prints a summary",
        e.name
    );
    let (ok, _, err) = run_iso(&p, &["install", e.name]);
    assert!(ok, "[{}] reinstall failed: {err}", e.name);
}

fn expect(name: &str) -> &'static Expect {
    SPAWNABLE.iter().find(|e| e.name == name).unwrap()
}

#[test]
fn claude_spawns_resumes_and_reinstalls() {
    check_spawnable(expect("claude"));
}

#[test]
fn codex_spawns_resumes_and_reinstalls() {
    check_spawnable(expect("codex"));
}

#[test]
fn pi_spawns_resumes_and_reinstalls() {
    check_spawnable(expect("pi"));
}

#[test]
fn omp_spawns_resumes_and_reinstalls() {
    check_spawnable(expect("omp"));
}

#[test]
fn freepi_spawns_resumes_and_reinstalls() {
    check_spawnable(expect("freepi"));
}

#[test]
fn opencode_spawns_resumes_and_reinstalls() {
    check_spawnable(expect("opencode"));
}

#[test]
fn freebuff_spawns_resumes_and_reinstalls() {
    check_spawnable(expect("freebuff"));
}

#[test]
fn unharnessed_spawns_resumes_and_reinstalls() {
    check_spawnable(expect("unharnessed"));
}

/// A harness that isolates each worker's conversation in a per-worker directory
/// must not leak it into a successor that reuses the worker name: `kill
/// --forget` removes the directory its driver reports, for every harness that
/// has one, not only for OMP (Unharnessed gained the same isolation later).
#[test]
fn forget_removes_the_conversation_directory_of_every_isolating_harness() {
    for (harness, dir) in [
        ("omp", "omp/sessions/mx-alpha"),
        ("unharnessed", "unharnessed/sessions/mx-alpha"),
    ] {
        let p = Project::new(&format!("forget-dir-{harness}"));
        fs::create_dir_all(state_dir(&p.dir)).unwrap();
        fs::write(
            state_dir(&p.dir).join("config.toml"),
            format!(
                "[general]\ndefault_harness = \"{harness}\"\nbrief = false\nstatus_hint = false\n\n[harnesses.{harness}]\ncommand = \"echo\"\nargs = []\nprompt = \"{{task}}\"\n"
            ),
        )
        .unwrap();
        let (ok, _, err) = p.run(&["worker", "spawn", "--name", "alpha", "--task", "x"]);
        assert!(ok, "[{harness}] spawn failed: {err}");
        let session_dir = state_dir(&p.dir).join(dir);
        assert!(
            session_dir.is_dir(),
            "[{harness}] the spawn plan created no per-worker directory"
        );
        // A removal that fails says so, and the retry finishes it.
        fs::remove_dir_all(&session_dir).unwrap();
        fs::write(&session_dir, "not a directory").unwrap();
        for _ in 0..2 {
            let (ok, _, err) = p.run(&["worker", "kill", "alpha", "--forget"]);
            assert!(!ok, "[{harness}] the transcript is still there");
            assert!(err.contains("cannot remove the transcript"), "{err}");
        }
        fs::remove_file(&session_dir).unwrap();
        fs::create_dir(&session_dir).unwrap();
        let (ok, _, err) = p.run(&["worker", "kill", "alpha", "--forget"]);
        assert!(ok, "[{harness}] forget failed: {err}");
        assert!(
            !session_dir.exists(),
            "[{harness}] the conversation directory survived --forget"
        );
    }
}

/// A declared alias has to work on every surface, not only on `mx install`:
/// `mx models free-pi`, `--harness free-pi` and `default_harness = "Free-Pi"`
/// name the same built-in, and an unknown name is still refused.
#[test]
fn a_declared_alias_names_the_harness() {
    let p = Project::new("harness-alias");
    for alias in ["free-pi", "Free_Pi", "un-harnessed"] {
        let (ok, out, err) = p.run(&["models", alias]);
        assert!(ok, "[{alias}] mx models refused a declared alias: {err}");
        assert!(!out.contains("no harness"), "[{alias}] not resolved: {out}");
    }
    // A name the registry does not know is still an error that lists the
    // configured harnesses, so a typo stays visible.
    let (ok, _out, err) = p.run(&["models", "nosuchharness"]);
    assert!(!ok, "an unknown harness must be refused");
    assert!(err.contains("known:"), "{err}");
    // The default harness written as an alias loads and is rewritten to the
    // configured spelling.
    fs::create_dir_all(state_dir(&p.dir)).unwrap();
    fs::write(
        state_dir(&p.dir).join("config.toml"),
        "[general]\ndefault_harness = \"Free-Pi\"\n",
    )
    .unwrap();
    let (ok, out, err) = p.run(&["config"]);
    assert!(ok, "[Free-Pi] the config did not load: {err}");
    assert!(out.contains("freepi"), "{out}");
}

#[test]
fn every_builtin_installs() {
    for name in ALL {
        let p = Project::new(&format!("harness-install-{name}"));
        let (ok, out, err) = run_iso(&p, &["install", name]);
        assert!(ok, "[{name}] install failed: {err}");
        assert!(!out.trim().is_empty(), "[{name}] install summary");
    }
}
