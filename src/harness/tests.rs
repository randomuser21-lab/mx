use super::builtin::BUILTINS;
use super::helpers::unharnessed_session_dir;
use super::*;
use std::path::{Path, PathBuf};

#[test]
fn a_configured_alias_resolves_to_its_builtin() {
    for (name, kind) in [
        ("claude", HarnessKind::Claude),
        ("codex", HarnessKind::Codex),
        ("prime", HarnessKind::Prime),
        ("omp", HarnessKind::Omp),
        ("pi", HarnessKind::Pi),
        ("prime-agent", HarnessKind::Prime),
        ("freepi", HarnessKind::Freepi),
        ("free-pi", HarnessKind::Freepi),
        ("free_pi", HarnessKind::Freepi),
        ("Free-Pi", HarnessKind::Freepi),
        ("freepi-fast", HarnessKind::Freepi),
        ("freebuff", HarnessKind::Freebuff),
        ("freebuff_ci", HarnessKind::Freebuff),
        ("prime-fast", HarnessKind::Prime),
        ("codex-fast", HarnessKind::Codex),
        ("fast-codex", HarnessKind::Codex),
        ("omp_fast", HarnessKind::Omp),
        ("Pi-Thing", HarnessKind::Pi),
        // The boundary rule also accepts a built-in as the prefix, which is
        // what the pre-refactor classifier did: `pi-an` was Pi, not custom.
        // Such a name is an alias by convention only, so it now warns.
        ("pi-an", HarnessKind::Pi),
        ("fx", HarnessKind::Fx),
        ("fx-ci", HarnessKind::Fx),
        ("jcode", HarnessKind::Jcode),
        ("j-code", HarnessKind::Jcode),
        ("jcode_fast", HarnessKind::Jcode),
        ("opencode", HarnessKind::Opencode),
        ("open-code", HarnessKind::Opencode),
        ("opencode_fast", HarnessKind::Opencode),
        ("unharnessed", HarnessKind::Unharnessed),
        ("un-harnessed", HarnessKind::Unharnessed),
        ("unharnessed_fast", HarnessKind::Unharnessed),
    ] {
        assert_eq!(HarnessKind::from_name(name), kind, "{name}");
        assert_eq!(
            HarnessKind::from_name(&name.to_ascii_uppercase()),
            kind,
            "{name}"
        );
    }
}

#[test]
fn a_custom_harness_stays_custom() {
    // A substring match turned `company` into OMP and handed it OMP flags.
    for name in ["company", "pilot", "pix", "code", "primes"] {
        assert_eq!(HarnessKind::from_name(name), HarnessKind::Custom, "{name}");
    }
    // The wrong classification also carried the wrong status source: a
    // custom harness must never wait on the Prime daemon roster.
    assert_eq!(HarnessKind::Custom.status_source(), StatusSource::Tmux);
    assert_eq!(
        HarnessKind::Prime.status_source(),
        StatusSource::PrimeRoster
    );
    assert!(!HarnessKind::Custom.is_omp());
    assert!(HarnessKind::Omp.is_omp());
    assert_eq!(HarnessKind::Custom.as_str(), "");
}

#[test]
fn a_harness_without_a_prompt_argument_receives_keys() {
    // The two free harnesses, jcode and freebuff, reject a positional
    // prompt, so the spawn has to type the task; every other built-in
    // keeps it in argv (OpenCode takes it through `--prompt`).
    assert_eq!(HarnessKind::Freepi.task_delivery(), TaskDelivery::Keys);
    assert_eq!(HarnessKind::Freebuff.task_delivery(), TaskDelivery::Keys);
    assert_eq!(HarnessKind::Jcode.task_delivery(), TaskDelivery::Keys);
    for kind in [
        HarnessKind::Claude,
        HarnessKind::Codex,
        HarnessKind::Prime,
        HarnessKind::Omp,
        HarnessKind::Pi,
        HarnessKind::Fx,
        HarnessKind::Opencode,
        HarnessKind::Unharnessed,
        HarnessKind::Custom,
    ] {
        assert_eq!(kind.task_delivery(), TaskDelivery::Argv, "{kind:?}");
    }
}

#[test]
fn freepi_keeps_its_conversation_across_a_restart_but_freebuff_does_not() {
    // free-pi keeps sessions on disk (`--continue` reloads the newest one
    // for the directory), so re-typing the task there would duplicate it.
    assert!(!HarnessKind::Freepi.retypes_task_on_resume());
    // freebuff accepted `--continue` and still opened an empty chat, so its
    // restart must hand the task over again.
    assert!(HarnessKind::Freebuff.retypes_task_on_resume());
    // jcode has no usable resume flag: a restart starts a fresh client, so
    // the task has to be typed again or the worker idles. OpenCode resumes
    // its own session through `--session` and re-sends the task from argv.
    assert!(HarnessKind::Jcode.retypes_task_on_resume());
    assert!(!HarnessKind::Opencode.retypes_task_on_resume());
    for kind in [
        HarnessKind::Claude,
        HarnessKind::Codex,
        HarnessKind::Prime,
        HarnessKind::Omp,
        HarnessKind::Pi,
        HarnessKind::Fx,
        HarnessKind::Opencode,
        HarnessKind::Unharnessed,
        HarnessKind::Custom,
    ] {
        assert!(!kind.retypes_task_on_resume(), "{kind:?}");
    }
}

#[test]
fn freepi_gets_a_single_line_and_a_burst_of_enters() {
    // A bracketed paste wedges free-pi's editor, and the first Enter after
    // its TUI paints is dropped, so it needs both deviations.
    assert!(!HarnessKind::Freepi.multiline_keys());
    assert!(HarnessKind::Freepi.submit_presses() >= 3);
    for kind in [
        HarnessKind::Freebuff,
        HarnessKind::Claude,
        HarnessKind::Pi,
        HarnessKind::Unharnessed,
    ] {
        assert!(kind.multiline_keys(), "{kind:?}");
        assert_eq!(kind.submit_presses(), 2, "{kind:?}");
    }
}

#[test]
fn opencode_delivers_its_task_in_argv_without_typing() {
    // OpenCode 2.4.2 takes the task through `--prompt` and pins a stable
    // `--session`, so nothing is typed and no Enter is pressed.
    assert_eq!(HarnessKind::Opencode.task_delivery(), TaskDelivery::Argv);
    assert_eq!(HarnessKind::Opencode.submit_presses(), 0);
    assert!(!HarnessKind::Opencode.retypes_task_on_resume());
}

#[test]
fn only_the_free_harnesses_jcode_and_opencode_report_a_login_file() {
    assert!(HarnessKind::Freepi.login_check().is_some());
    assert!(HarnessKind::Freebuff.login_check().is_some());
    assert!(HarnessKind::Jcode.login_check().is_some());
    // Unharnessed keeps provider credentials in its agent dir.
    let uh = HarnessKind::Unharnessed.login_check().unwrap();
    assert!(uh.path.ends_with(".unharnessed/auth.json"), "{:?}", uh.path);
    // OpenCode keeps its credentials in its config home; the check is what
    // tells `mx doctor` that a worker can only ask for a login.
    let check = HarnessKind::Opencode.login_check().unwrap();
    assert!(
        check.path.ends_with("opencode/auth.json"),
        "{:?}",
        check.path
    );
    assert!(HarnessKind::Claude.login_check().is_none());
    assert!(HarnessKind::Fx.login_check().is_none());
    assert!(HarnessKind::Pi.login_check().is_none());
    assert!(HarnessKind::Custom.login_check().is_none());
}

#[test]
fn jcode_gets_a_private_daemon_socket() {
    let root = crate::util::TempRoot::new("hjcode");
    let policy = crate::policy::ToolPolicy::all();
    let ctx = HarnessCtx {
        worker: "w",
        parent: "p",
        root: root.path(),
        dir: root.path(),
        socket: "mx",
        policy: &policy,
        session: "mx-w",
        resume: false,
        fresh: false,
    };
    let plan = HarnessKind::Jcode.driver().spawn_plan(&ctx).unwrap();
    assert_eq!(plan.args[0], "--socket");
    assert!(
        plan.args[1].starts_with(
            &crate::util::project_state_dir(root.path())
                .join("jcode")
                .display()
                .to_string()
        ),
        "{:?}",
        plan.args
    );
    assert!(plan.args[1].ends_with("mx-w.sock"), "{:?}", plan.args);
    // A second spawn for the same worker reuses the socket path, so a
    // restart reattaches to the daemon that inherited its environment.
    let again = HarnessKind::Jcode.driver().spawn_plan(&ctx).unwrap();
    assert_eq!(plan.args, again.args);
}

#[test]
fn unharnessed_gets_a_private_session_directory_on_every_launch() {
    let root = crate::util::TempRoot::new("huh");
    let policy = crate::policy::ToolPolicy::all();
    let ctx = HarnessCtx {
        worker: "w",
        parent: "p",
        root: root.path(),
        dir: root.path(),
        socket: "mx",
        policy: &policy,
        session: "mx-w",
        resume: false,
        fresh: false,
    };
    let plan = HarnessKind::Unharnessed.driver().spawn_plan(&ctx).unwrap();
    assert_eq!(plan.args[0], "--session-dir");
    assert_eq!(
        plan.args[1],
        unharnessed_session_dir(root.path(), "mx-w")
            .display()
            .to_string()
    );
    // `--continue` is the configured resume_args, not a spawn-plan flag, so
    // the plan never carries it (a resume replaces the prompt with it).
    assert!(
        !plan.args.contains(&"--continue".to_string()),
        "{:?}",
        plan.args
    );
    // A resume sets the same private directory, so --continue reloads only
    // this worker's conversation.
    let resumed = HarnessCtx {
        resume: true,
        ..ctx
    };
    let plan = HarnessKind::Unharnessed
        .driver()
        .spawn_plan(&resumed)
        .unwrap();
    assert_eq!(
        plan.args[1],
        unharnessed_session_dir(root.path(), "mx-w")
            .display()
            .to_string()
    );
}

#[test]
fn the_key_typed_harnesses_that_start_fresh_retype_on_resume() {
    // jcode has no usable resume flag, so a restart launches a fresh client;
    // without retyping, the worker would sit idle. freebuff retypes because
    // its --continue opens an empty chat. freepi is the exception: it keeps
    // its conversation across --continue. OpenCode resumes via --session and
    // re-sends the task from argv, so it never retypes.
    assert!(HarnessKind::Jcode.retypes_task_on_resume());
    assert!(!HarnessKind::Opencode.retypes_task_on_resume());
    assert!(HarnessKind::Freebuff.retypes_task_on_resume());
    assert!(!HarnessKind::Freepi.retypes_task_on_resume());
}

#[test]
fn every_builtin_is_fully_wired() {
    // The static half of "perfectly supported": every built-in name
    // resolves to a non-Custom driver, round-trips through as_str, has a
    // default config entry with a non-empty command, and its spawn plan is
    // well-formed on both a fresh launch and a resume (no panic, and a
    // resume of an isolating harness carries --continue).
    let cfg = crate::config::Config::default();
    for builtin in BUILTINS {
        let name = builtin.name;
        let kind = HarnessKind::from_name(name);
        assert_ne!(kind, HarnessKind::Custom, "{name} is a built-in");
        assert_eq!(kind.as_str(), name, "{name} round-trips");
        let driver = kind.driver();
        let h = cfg.harness(name).unwrap_or_else(|| panic!("{name} config"));
        assert!(!h.command.trim().is_empty(), "{name} command");

        let root = crate::util::TempRoot::new("wire");
        let policy = crate::policy::ToolPolicy::all();
        let base = HarnessCtx {
            worker: "w",
            parent: "p",
            root: root.path(),
            dir: root.path(),
            socket: "mx",
            policy: &policy,
            session: "mx-w",
            resume: false,
            fresh: false,
        };
        // Codex's spawn plan writes a trust profile under CODEX_HOME (the
        // real home here); the isolated integration suite covers it, so the
        // static check skips the plan for Codex to avoid touching $HOME.
        if matches!(kind, HarnessKind::Codex) {
            continue;
        }
        let fresh = driver.spawn_plan(&base).expect("fresh spawn plan");
        let resumed = driver
            .spawn_plan(&HarnessCtx {
                resume: true,
                ..base
            })
            .expect("resume spawn plan");
        // A resume that isolates a worker's conversation carries --continue
        // (OMP via the plan; the configured-resume harnesses via argv).
        if matches!(kind, HarnessKind::Omp) {
            assert!(resumed.args.contains(&"--continue".to_string()), "{name}");
            assert!(!fresh.args.contains(&"--continue".to_string()), "{name}");
        }
    }
}

#[test]
fn jcode_falls_back_to_a_per_worker_directory_when_sun_path_overflows() {
    let base = crate::util::TempRoot::new("hjcode-long");
    let deep = base.join(concat!(
        "a-deep-project-root-",
        "0123456789-0123456789-0123456789-0123456789-0123456789-",
        "0123456789-0123456789-0123456789-0123456789-0123456789-",
        "0123456789-0123456789"
    ));
    std::fs::create_dir_all(&deep).unwrap();
    let policy = crate::policy::ToolPolicy::all();
    // A plain fn rather than a closure: the context borrows the policy,
    // and a closure cannot express that lifetime in its return type.
    fn ctx<'a>(
        root: &'a Path,
        policy: &'a crate::policy::ToolPolicy,
        session: &'a str,
    ) -> HarnessCtx<'a> {
        HarnessCtx {
            worker: "w",
            parent: "p",
            root,
            dir: root,
            socket: "mx",
            policy,
            session,
            resume: false,
            fresh: false,
        }
    }
    let first = HarnessKind::Jcode
        .driver()
        .spawn_plan(&ctx(deep.as_path(), &policy, "mx-w"))
        .unwrap();
    let socket = PathBuf::from(&first.args[1]);
    // A socket path must fit sun_path (108 bytes including the NUL), and
    // the fallback directory must be outside the project: the project is
    // what overflowed.
    assert!(socket.as_os_str().len() < 108, "{}", socket.display());
    assert!(
        !socket.starts_with(&deep),
        "{} stayed under the deep root",
        socket.display()
    );
    assert!(
        socket.starts_with(std::env::temp_dir())
            || socket.starts_with(crate::util::runtime_dir()),
        "{} is not under a runtime directory",
        socket.display()
    );
    // Two jcode workers must never share a directory, or they
    // would share one daemon and one identity.
    let second = HarnessKind::Jcode
        .driver()
        .spawn_plan(&ctx(deep.as_path(), &policy, "mx-other"))
        .unwrap();
    assert_ne!(first.args, second.args, "{:?}", second.args);
    assert_ne!(
        socket.parent(),
        PathBuf::from(&second.args[1]).parent(),
        "two workers share a socket directory"
    );
}