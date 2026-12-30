use super::builtins::unharnessed::unharnessed_session_dir;
use super::builtins::{claude, codex, freebuff, freepi, omp, opencode, pi, unharnessed};
use super::*;

#[test]
fn a_configured_alias_resolves_to_its_builtin() {
    for (name, expected) in [
        ("claude", "claude"),
        ("codex", "codex"),
        ("omp", "omp"),
        ("pi", "pi"),
        ("freepi", "freepi"),
        ("free-pi", "freepi"),
        ("free_pi", "freepi"),
        ("Free-Pi", "freepi"),
        ("freepi-fast", "freepi"),
        ("codex-fast", "codex"),
        ("fast-codex", "codex"),
        ("omp_fast", "omp"),
        ("Pi-Thing", "pi"),
        // The boundary rule also accepts a built-in as the prefix, which is
        // what the pre-refactor classifier did: `pi-an` was Pi, not custom.
        // Such a name is an alias by convention only, so it now warns.
        ("pi-an", "pi"),
        ("opencode", "opencode"),
        ("open-code", "opencode"),
        ("opencode_fast", "opencode"),
        ("unharnessed", "unharnessed"),
        ("un-harnessed", "unharnessed"),
        ("unharnessed_fast", "unharnessed"),
    ] {
        assert_eq!(from_name(name).spec.name, expected, "{name}");
        assert_eq!(
            from_name(&name.to_ascii_uppercase()).spec.name,
            expected,
            "{name}"
        );
    }
}

#[test]
fn a_custom_harness_stays_custom() {
    // A substring match turned `company` into OMP and handed it OMP flags.
    for name in ["company", "pilot", "pix", "code", "primes"] {
        assert_eq!(from_name(name).spec.name, "", "{name}");
    }
}

#[test]
fn a_harness_without_a_prompt_argument_receives_keys() {
    // free-pi and freebuff reject a positional prompt, so the spawn types the
    // task into their TUI; every other built-in keeps it in argv (OpenCode
    // takes it through `--prompt`).
    for builtin in [&freepi::BUILTIN, &freebuff::BUILTIN] {
        assert_eq!(
            builtin.task_delivery(),
            TaskDelivery::Keys,
            "{}",
            builtin.spec.name
        );
        assert_eq!(builtin.spec.prompt, "", "{}", builtin.spec.name);
    }
    for builtin in [
        &claude::BUILTIN,
        &codex::BUILTIN,
        &omp::BUILTIN,
        &pi::BUILTIN,
        &opencode::BUILTIN,
        &unharnessed::BUILTIN,
    ] {
        assert_eq!(
            builtin.task_delivery(),
            TaskDelivery::Argv,
            "{}",
            builtin.spec.name
        );
    }
}

#[test]
fn every_builtin_declares_whether_a_restart_keeps_its_conversation() {
    // Pinning the answer per built-in keeps a new driver from inheriting the
    // wrong side silently (a duplicated task on one side, an empty
    // conversation on the other). `resume_args` continue a conversation, and so
    // does a driver that takes the id mx chose.
    let root = crate::util::TempRoot::new("hresume");
    for (builtin, expected) in [
        (&claude::BUILTIN, true),
        (&codex::BUILTIN, false),
        (&freebuff::BUILTIN, true),
        (&omp::BUILTIN, true),
        (&pi::BUILTIN, true),
        (&freepi::BUILTIN, true),
        (&opencode::BUILTIN, true),
        (&unharnessed::BUILTIN, true),
    ] {
        let name = builtin.spec.name;
        let by_args = !builtin.spec.resume_args.is_empty();
        // Codex's plan writes under CODEX_HOME, which is the real one here.
        let by_id = !by_args && !std::ptr::eq(builtin, &raw const codex::BUILTIN) && {
            let ctx = HarnessCtx {
                command: builtin.spec.command,
                conversation: "ID-SENTINEL",
                resume: true,
                ..test_ctx(root.path())
            };
            let plan = builtin.driver.spawn_plan(&ctx).unwrap();
            plan.args.iter().any(|arg| arg.contains("ID-SENTINEL"))
        };
        assert_eq!(by_args || by_id, expected, "{name}");
    }
}

fn test_ctx(root: &std::path::Path) -> HarnessCtx<'_> {
    HarnessCtx {
        worker: "w",
        root,
        dir: root,
        session: "mx-w",
        command: "",
        args: &[],
        conversation: "",
        resume: false,
    }
}

/// P0-04, P1-07: the id mx chose is what a restart continues, and a user's own
/// choice in `args` wins over it.
#[test]
fn claude_and_opencode_pin_the_conversation_of_their_worker() {
    let root = crate::util::TempRoot::new("hpin");
    let plan = |builtin: &Builtin, args: &[String], resume: bool| {
        let ctx = HarnessCtx {
            command: builtin.spec.command,
            args,
            conversation: "0b9e-id",
            resume,
            ..test_ctx(root.path())
        };
        builtin.driver.spawn_plan(&ctx).unwrap().args
    };
    let claude = |args: &[String], resume| plan(&claude::BUILTIN, args, resume);
    assert_eq!(claude(&[], false), ["--session-id", "0b9e-id"]);
    assert_eq!(claude(&[], true), ["--resume", "0b9e-id"]);
    let own = ["--resume=mine".to_string()];
    assert!(claude(&own, true).is_empty());

    let first = plan(&opencode::BUILTIN, &[], false);
    let key = crate::util::slugify(&crate::util::session_key("w", root.path()));
    assert_eq!(
        first,
        ["--session".to_string(), format!("ses_{key}-0b9e-id")]
    );
    assert_eq!(first, plan(&opencode::BUILTIN, &[], true));
    let own = ["-c".to_string()];
    assert!(plan(&opencode::BUILTIN, &own, true).is_empty());

    // The record of an older mx: the id that one used, on a resume only.
    let old = |resume, command: &str| {
        let ctx = HarnessCtx {
            command,
            resume,
            ..test_ctx(root.path())
        };
        opencode::BUILTIN.driver.spawn_plan(&ctx).unwrap().args
    };
    assert_eq!(old(true, "/opt/bin/opencode"), ["--session", "ses_mx-w"]);
    assert!(old(false, "opencode").is_empty());
    assert!(old(true, "my-opencode").is_empty());
    // A wrapper may refuse flags it does not know.
    let ctx = HarnessCtx {
        command: "claude-router",
        conversation: "0b9e-id",
        ..test_ctx(root.path())
    };
    assert!(claude::BUILTIN
        .driver
        .spawn_plan(&ctx)
        .unwrap()
        .args
        .is_empty());
}

#[test]
fn freepi_gets_a_single_line_and_a_burst_of_enters() {
    // A bracketed paste wedges free-pi's editor, and the first Enter after
    // its TUI paints is dropped, so it needs both deviations.
    assert!(!freepi::BUILTIN.multiline_keys());
    assert!(freepi::BUILTIN.submit_presses() >= 3);
    for builtin in [&claude::BUILTIN, &pi::BUILTIN, &unharnessed::BUILTIN] {
        assert!(builtin.multiline_keys(), "{}", builtin.spec.name);
        assert_eq!(builtin.submit_presses(), 2, "{}", builtin.spec.name);
    }
}

#[test]
fn opencode_delivers_its_task_in_argv_without_typing() {
    // OpenCode 2.4.2 takes the task through `--prompt`, so nothing is typed and
    // no Enter is pressed.
    assert_eq!(opencode::BUILTIN.task_delivery(), TaskDelivery::Argv);
    assert_eq!(opencode::BUILTIN.submit_presses(), 0);
    // A restart prompts it again, in the session the driver pins.
    assert!(opencode::BUILTIN.spec.resume_args.is_empty());
}

fn brief_vars(brief: &str) -> crate::config::Vars<'_> {
    crate::config::Vars {
        name: "w",
        task: "TASK-SENTINEL",
        dir: "/tmp",
        session: "mx-w",
        orchestrator: "main",
        parent: "p",
        root: "/tmp",
        brief,
        model: "",
        plan_args: &[],
        home: "",
        uid: "",
        runtime: "",
        objective: "",
        objective_text: "",
    }
}

#[test]
fn opencode_carries_the_brief_in_its_prompt_argv() {
    // HA-01 option F: no system-prompt flag
    // exists, so the per-worker brief rides in `--prompt` ahead of the
    // task (the free-pi user-text precedent, delivered by argv instead
    // of keys). The exact command pins the order.
    let cfg = crate::config::Config::default();
    let h = cfg.harness("opencode").unwrap();
    let cmd = h.build_command(&brief_vars("BRIEF-SENTINEL"));
    assert_eq!(
        cmd,
        "opencode --prompt 'BRIEF-SENTINEL\n\nYour first task:\nTASK-SENTINEL'"
    );
    // Brief disabled (`general.brief = false`): the brief expands empty
    // and only the label remains ahead of the task. Accepted and pinned
    // here (spike section F); no brief text is delivered.
    let cmd = h.build_command(&brief_vars(""));
    assert_eq!(
        cmd,
        "opencode --prompt '\n\nYour first task:\nTASK-SENTINEL'"
    );
    assert!(!cmd.contains("BRIEF-SENTINEL"), "{cmd}");
}

#[test]
fn every_builtin_receives_the_brief_through_its_channel() {
    // The matrix the HA-01 spike asked for: one named channel per
    // built-in, plus `brief = false` delivering nothing. Channels that
    // are not argv (`MX_BRIEF` for OMP, typed keys for free-pi) are
    // pinned by the spec/driver facts that select them; the text
    // assembly for keys lives in `worker::session` and is covered by
    // the spawn integration suites, not by this spec-level matrix.
    const BRIEF: &str = "BRIEF-SENTINEL";
    // A new built-in must be given a channel here before this passes.
    let handled: Vec<&str> = BUILTINS.iter().map(|b| b.spec.name).collect();
    assert_eq!(
        handled,
        [
            "claude",
            "codex",
            "freebuff",
            "omp",
            "pi",
            "freepi",
            "opencode",
            "unharnessed"
        ]
    );

    let cfg = crate::config::Config::default();
    // System-prompt argv: brief ahead of the task, and a blank brief
    // injects no empty system-prompt flag at all.
    for (name, flag) in [
        ("claude", "--append-system-prompt"),
        ("pi", "--append-system-prompt"),
        ("unharnessed", "--append-system-prompt"),
        ("codex", "developer_instructions="),
    ] {
        let h = cfg.harness(name).unwrap_or_else(|| panic!("{name} config"));
        let cmd = h.build_command(&brief_vars(BRIEF));
        let brief_at = cmd.find(BRIEF).unwrap_or_else(|| panic!("{name}: {cmd}"));
        let task_at = cmd
            .find("TASK-SENTINEL")
            .unwrap_or_else(|| panic!("{name}: {cmd}"));
        assert!(brief_at < task_at, "{name}: {cmd}");
        let empty = h.build_command(&brief_vars(""));
        assert!(!empty.contains(BRIEF), "{name}: {empty}");
        assert!(!empty.contains(flag), "{name}: {empty}");
    }

    // OpenCode: brief + task in the single `--prompt` argv value
    // (exact pin in `opencode_carries_the_brief_in_its_prompt_argv`).
    let oc = cfg.harness("opencode").unwrap();
    let cmd = oc.build_command(&brief_vars(BRIEF));
    assert!(
        cmd.find(BRIEF).unwrap() < cmd.find("TASK-SENTINEL").unwrap(),
        "{cmd}"
    );

    // OMP: argv carries no brief (its `--append-system-prompt` would replace
    // `.omp/APPEND_SYSTEM.md` instead of adding to it); the brief travels as
    // `MX_BRIEF`, which the spawn exports to every worker. Pin both halves so
    // neither a duplicate argv brief nor a dropped env brief can slip in.
    assert!(omp::BUILTIN.spec.brief_args.is_empty());
    let omp_cfg = cfg.harness("omp").unwrap();
    assert!(
        !omp_cfg.build_command(&brief_vars(BRIEF)).contains(BRIEF),
        "omp argv must not duplicate the MX_BRIEF brief"
    );
    let envs = crate::worker::build_envs(
        "w",
        "mx-w",
        "main",
        std::path::Path::new("/tmp"),
        "p",
        1,
        BRIEF,
        "mx",
    );
    assert_eq!(
        envs.iter()
            .find(|(k, _)| k == "MX_BRIEF")
            .map(|(_, v)| v.as_str()),
        Some(BRIEF)
    );

    // free-pi: no argv channel at all; the task (with the brief
    // prepended by `worker::session`) is typed via Keys delivery.
    assert_eq!(freepi::BUILTIN.task_delivery(), TaskDelivery::Keys);
    assert!(freepi::BUILTIN.spec.brief_args.is_empty());
    assert!(freepi::BUILTIN.spec.prompt.is_empty());
    let free = cfg.harness("freepi").unwrap();
    let cmd = free.build_command(&brief_vars(BRIEF));
    assert!(!cmd.contains(BRIEF), "{cmd}");
    assert!(!cmd.contains("TASK-SENTINEL"), "{cmd}");

    // Custom fallback: the catch-all identity itself has no channel
    // (empty spec, Argv delivery by driver default), so a configured
    // custom harness receives the brief only when its config declares
    // a `{brief}` template -- which `build_command` then expands like
    // a built-in's `brief_args`.
    let custom = from_name("company");
    assert_eq!(custom.spec.name, "");
    assert!(custom.spec.brief_args.is_empty() && custom.spec.args.is_empty());
    let configured = crate::config::Harness {
        name: "company".into(),
        label: "Company".into(),
        command: "company".into(),
        args: vec![],
        prompt: "{task}".into(),
        brief_args: vec!["--append-system-prompt".into(), "{brief}".into()],
        resume_args: vec![],
        model_args: vec![],
        models: vec![],
        models_command: vec![],
        models_json_key: String::new(),
        models_column: 0,
        models_skip_lines: 0,
        enabled: true,
    };
    assert!(configured.build_command(&brief_vars(BRIEF)).contains(BRIEF));
}

#[test]
fn the_free_harnesses_and_opencode_report_a_login_file() {
    assert!(freepi::BUILTIN.login_check().is_some());
    // Unharnessed keeps provider credentials in its agent dir.
    let uh = unharnessed::BUILTIN.login_check().unwrap();
    assert!(uh.path.ends_with(".unharnessed/auth.json"), "{:?}", uh.path);
    // OpenCode may keep its login in a database mx does not read: a check is
    // only reported for a file that exists, so doctor never says "signed out".
    if let Some(check) = opencode::BUILTIN.login_check() {
        assert!(check.path.is_file(), "{:?}", check.path);
    }
    assert!(claude::BUILTIN.login_check().is_none());
    assert!(pi::BUILTIN.login_check().is_none());
    assert!(from_name("company").login_check().is_none());
}

#[test]
fn unharnessed_gets_a_private_session_directory_on_every_launch() {
    let root = crate::util::TempRoot::new("huh");
    let ctx = test_ctx(root.path());
    let plan = unharnessed::BUILTIN.driver.spawn_plan(&ctx).unwrap();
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
    // A resume sets the same private directory, so --continue (the configured
    // resume_args) reloads only this worker's conversation.
    let plan = unharnessed::BUILTIN.driver.spawn_plan(&ctx).unwrap();
    assert_eq!(
        plan.args[1],
        unharnessed_session_dir(root.path(), "mx-w")
            .display()
            .to_string()
    );
}

#[test]
fn every_builtin_is_fully_wired() {
    // The static half of "perfectly supported": every built-in name
    // resolves to a non-Custom driver, round-trips through as_str, has a
    // default config entry with a non-empty command, and its spawn plan is
    // well-formed (no panic, and no --continue in it).
    let cfg = crate::config::Config::default();
    for builtin in BUILTINS {
        let name = builtin.spec.name;
        let kind = from_name(name);
        assert_eq!(kind.spec.name, name, "{name} round-trips");
        let driver = kind.driver;
        let h = cfg.harness(name).unwrap_or_else(|| panic!("{name} config"));
        assert!(!h.command.trim().is_empty(), "{name} command");

        let root = crate::util::TempRoot::new("wire");
        let base = test_ctx(root.path());
        // Codex's spawn plan writes a trust profile under CODEX_HOME (the
        // real home); the isolated integration suite covers it, so the
        // static check skips the plan for Codex to avoid touching $HOME.
        if std::ptr::eq(kind, &raw const codex::BUILTIN) {
            continue;
        }
        let fresh = driver.spawn_plan(&base).expect("spawn plan");
        assert!(
            !fresh.args.contains(&"--continue".to_string()),
            "{name}: --continue belongs to resume_args, not the plan"
        );
        // A harness that isolates a worker's conversation owns a directory the
        // forget path can remove, and says so through the driver.
        if std::ptr::eq(kind, &raw const omp::BUILTIN)
            || std::ptr::eq(kind, &raw const unharnessed::BUILTIN)
            || std::ptr::eq(kind, &raw const pi::BUILTIN)
        {
            assert!(
                kind.session_state_dir(root.path(), "mx-w").is_some(),
                "{name} isolates a directory but reports none"
            );
        }
    }
}

/// Compare one configured `Vec<String>` field against the registry's
/// `&'static [&'static str]`: same values, same order. A list that is merely
/// the right length is exactly how a dropped argument hides.
fn assert_same_list(name: &str, field: &str, configured: &[String], spec: &[&str]) {
    let configured: Vec<&str> = configured.iter().map(String::as_str).collect();
    assert_eq!(
        configured, spec,
        "{name}: config `{field}` drifted from the built-in spec"
    );
}

#[test]
fn every_builtin_matches_its_default_config_entry() {
    // `Config::default().harnesses` is copied out of `BUILTINS`
    // (`config::spec::builtin_harnesses`), but nothing made the two tables
    // agree: a built-in added, renamed or re-flagged only under
    // `src/harness/builtins/` silently drops out of `mx config`, `mx doctor`,
    // `mx models` and `mx worker spawn --harness` without a red test. Pin
    // every field the copy carries, iterating the registry so a new harness is
    // covered without editing this test.
    let cfg = crate::config::Config::default();
    for builtin in BUILTINS {
        let spec = builtin.spec;
        let h = cfg
            .harnesses
            .iter()
            .find(|h| h.name == spec.name)
            .unwrap_or_else(|| panic!("{}: missing from the default config", spec.name));
        assert!(h.enabled, "{}: disabled in the default config", spec.name);
        assert_eq!(h.label, spec.label, "{}: label", spec.name);
        assert_eq!(h.command, spec.command, "{}: command", spec.name);
        assert_eq!(h.prompt, spec.prompt, "{}: prompt", spec.name);
        assert_eq!(
            h.models_json_key, spec.models_json_key,
            "{}: models_json_key",
            spec.name
        );
        assert_eq!(
            h.models_column, spec.models_column,
            "{}: models_column",
            spec.name
        );
        assert_eq!(
            h.models_skip_lines, spec.models_skip_lines,
            "{}: models_skip_lines",
            spec.name
        );
        assert_same_list(spec.name, "args", &h.args, spec.args);
        assert_same_list(spec.name, "brief_args", &h.brief_args, spec.brief_args);
        assert_same_list(spec.name, "resume_args", &h.resume_args, spec.resume_args);
        assert_same_list(spec.name, "model_args", &h.model_args, spec.model_args);
        assert_same_list(spec.name, "models", &h.models, spec.models);
        assert_same_list(
            spec.name,
            "models_command",
            &h.models_command,
            spec.models_command,
        );
        // And the config the rest of mx reads sees it as enabled: `harness()`
        // filters on the flag, so a disabled copy looks like a missing one.
        assert!(
            cfg.harness(spec.name).is_some(),
            "{}: not reachable through Config::harness",
            spec.name
        );
    }
}

#[test]
fn builtin_names_lists_the_registry_in_order() {
    // `mx install <unknown>` prints `builtin_names()`. Derive the expected
    // list from the registry (a hand-copied one would need editing on every
    // new harness and would protect nothing), and compare as a list so an
    // order change — which reorders `mx config` and the spawn form — is caught.
    let expected: Vec<&str> = BUILTINS.iter().map(|b| b.spec.name).collect();
    let listed = builtin_names();
    let printed: Vec<&str> = listed.split(", ").collect();
    assert_eq!(printed, expected);
}

#[test]
fn every_builtin_name_and_alias_is_unique_and_resolves() {
    // A name or alias declared twice makes `from_name` return whichever entry
    // comes first in `BUILTINS`, so a worker silently gets the wrong driver,
    // flags and status source. Fold to lowercase because the exact lookup is
    // ASCII-case-insensitive.
    let mut seen: std::collections::HashMap<String, &str> = std::collections::HashMap::new();
    for &builtin in BUILTINS {
        for declared in std::iter::once(builtin.spec.name).chain(builtin.aliases.iter().copied()) {
            let lower = declared.to_ascii_lowercase();
            if let Some(previous) = seen.insert(lower, builtin.spec.name) {
                panic!(
                    "`{declared}` is declared by both `{previous}` and `{}`",
                    builtin.spec.name
                );
            }
            // Both spellings the lookup accepts must land on this exact entry,
            // not on a namesake further down the table.
            assert!(
                std::ptr::eq(from_name(declared), builtin),
                "{declared} resolves to `{}`",
                from_name(declared).spec.name
            );
            let upper = declared.to_ascii_uppercase();
            assert!(
                std::ptr::eq(from_name(&upper), builtin),
                "{upper} resolves to `{}`",
                from_name(&upper).spec.name
            );
        }
    }
}
