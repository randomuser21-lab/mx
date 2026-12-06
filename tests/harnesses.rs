mod common;

// Aggressive, data-driven coverage for every built-in harness. Each harness is
// spawned, restarted (resume), restarted --fresh and installed through the real
// binary with a fake tmux on PATH, and the argv log (the contract) is asserted.
//
// The harness command is overridden to a harmless executable that exists, so
// the test never needs the real agent installed; the driver (spawn plan, MCP
// wiring, resume flags) is chosen by harness *name* and is exercised unchanged.
// HOME/XDG/CODEX/OPENCODE/UNHARNESSED are redirected into the temp project so a
// run leaves no residue in the real home directory.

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
    /// is re-sent (empty resume_args); for Keys it means the task is re-typed
    /// (retypes_task_on_resume, true only for freebuff). Harnesses that restore
    /// their own conversation set this false.
    retypes: bool,
}

// Prime is excluded from the spawn/restart loop: its status comes from a
// resident daemon that the fake tmux does not emulate, and tests/prime.rs
// already drives it with a fake daemon. It is still installed and checked
// statically below.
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
        retypes: true,
    },
    Expect {
        name: "fx",
        delivery: Delivery::Argv,
        resume_continue: false,
        retypes: true,
    },
    Expect {
        name: "jcode",
        delivery: Delivery::Keys,
        resume_continue: false,
        retypes: true,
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
    "prime",
    "omp",
    "pi",
    "freepi",
    "freebuff",
    "fx",
    "jcode",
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
            "OPENCODE_CONFIG_HOME".to_string(),
            p.dir.join("opencode-home").display().to_string(),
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
/// field (resume_args, brief_args, prompt) and disable the multi-line brief so
/// the task stays on one logged line.
fn write_config(p: &Project, name: &str) {
    fs::create_dir_all(p.dir.join(".mx")).unwrap();
    fs::write(
        p.dir.join(".mx/config.toml"),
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
            )
        }
        (Delivery::Argv, true) => {
            assert!(
                resumed.contains(task),
                "[{}] resume resends: {resumed}",
                e.name
            )
        }
        (Delivery::Keys, false) => {
            assert_eq!(
                sent_texts(&p).matches(task).count(),
                typed_before,
                "[{}] keys not retyped",
                e.name
            )
        }
        (Delivery::Keys, true) => {
            assert!(
                sent_texts(&p).matches(task).count() > typed_before,
                "[{}] keys retyped",
                e.name
            )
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
fn freebuff_spawns_resumes_and_reinstalls() {
    check_spawnable(expect("freebuff"));
}

#[test]
fn fx_spawns_resumes_and_reinstalls() {
    check_spawnable(expect("fx"));
}

#[test]
fn jcode_spawns_resumes_and_reinstalls() {
    check_spawnable(expect("jcode"));
}

#[test]
fn opencode_spawns_resumes_and_reinstalls() {
    check_spawnable(expect("opencode"));
}

#[test]
fn unharnessed_spawns_resumes_and_reinstalls() {
    check_spawnable(expect("unharnessed"));
}

#[test]
fn every_builtin_installs_including_prime() {
    for name in ALL {
        let p = Project::new(&format!("harness-install-{name}"));
        let (ok, out, err) = run_iso(&p, &["install", name]);
        assert!(ok, "[{name}] install failed: {err}", name = name);
        assert!(
            !out.trim().is_empty(),
            "[{name}] install summary",
            name = name
        );
    }
}

// `from_name` runs for every worker of every list, so a name that only
// resolves to a built-in by convention (`omp-local`) must warn once per
// process, not once per call, and must never panic on the poisoned-lock path.
// Two records with that harness make one `worker list` call `from_name` several
// times in a single process; the fake tmux and fake binary keep it hermetic.
#[test]
fn undeclared_alias_warns_once_per_process() {
    let p = Project::new("harness-alias-warn");
    install_fake_bin(&p);
    write_config(&p, "omp-local");
    write_record(
        &p.dir,
        "w1.json",
        "w1",
        "sess-1",
        "omp-local",
        "running",
        "t",
        "",
    );
    write_record(
        &p.dir,
        "w2.json",
        "w2",
        "sess-2",
        "omp-local",
        "running",
        "t",
        "",
    );

    let (ok, _out, err) = run_iso(&p, &["worker", "list"]);
    assert!(ok, "worker list panicked or failed: {err}");
    assert!(
        err.contains("omp-local") && err.contains("is not a built-in name"),
        "expected an undeclared-alias warning: {err}"
    );
    assert_eq!(
        err.matches("is not a built-in name").count(),
        1,
        "warn-once per process: {err}"
    );
}
