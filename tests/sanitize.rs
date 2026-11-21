mod common;

use std::fs;
use common::*;
#[test]
fn list_sanitizes_worker_task_text() {
    let p = Project::new("sanitize");
    write_config(&p.dir);
    let task = "safe\x1b]52;c;cHduZWQ=\x07\x1b]8;;http://evil.example\x07CLICK\x1b]8;;\x07\x1b]0;owned\x07";
    let (ok, out, err) = p.run(&["worker", "spawn", "--name", "evil", "--task", task]);
    assert!(ok, "{err}");
    assert!(
        !out.contains('\x1b') && !out.contains('\x07'),
        "spawn echoed the raw task: {out:?}"
    );

    let (ok, out, err) = p.run(&["worker", "list"]);
    assert!(ok, "{err}");
    assert!(
        out.contains("evil"),
        "the worker must still be listed: {out}"
    );
    assert!(out.contains("safe"), "the visible text survives: {out:?}");
    assert!(
        !out.contains('\x1b') && !out.contains('\x07'),
        "list leaked a terminal escape from the record: {out:?}"
    );

    // `--json` is a machine interface and must stay byte-exact: the escape is
    // still escaped in the JSON text, never dropped from the value.
    let (ok, out, err) = p.run(&["worker", "list", "--json"]);
    assert!(ok, "{err}");
    assert!(
        out.contains("\\u001b"),
        "json must keep the record intact: {out}"
    );
}

/// Every string field of a record — not just `task` — is untrusted display
/// data. This poisons name, session, harness, status and task at once and
/// checks the listing, the capture error and the status line.
#[test]
fn record_fields_are_sanitized_across_human_commands() {
    let p = Project::new("sanitize-fields");
    write_config(&p.dir);
    let evil = "\x1b]0;owned\x07";
    let name = format!("victim{evil}");
    let session = format!("mx-victim{evil}");
    let harness = format!("claude{evil}");
    let status = format!("running{evil}");
    let task = format!("task{evil}");
    write_record(
        &p.dir,
        "victim.json",
        &name,
        &session,
        &harness,
        &status,
        &task,
        "",
    );

    let (ok, out, err) = p.run(&["worker", "list"]);
    assert!(ok, "{err}");
    assert_no_escapes(&out, "list stdout");
    assert_no_escapes(&err, "list stderr");
    assert!(out.contains("claude"), "harness is still visible: {out:?}");

    // The `--json` branch stays byte-exact: the record value survives, escaped.
    let (ok, out, err) = p.run(&["worker", "list", "--json"]);
    assert!(ok, "{err}");
    assert!(out.contains("\\u001b"), "json keeps the value: {out}");
    assert_no_escapes(&err, "list --json stderr");

    // capture with no live session builds the error from the poisoned name.
    let (ok, out, err) = p.run(&["worker", "capture", &name]);
    assert!(!ok);
    assert_no_escapes(&err, "capture stderr");
    assert_no_escapes(&out, "capture stdout");

    // status echoes the record's name after writing it.
    let (ok, out, err) = p.run(&["worker", "status", &name, "running"]);
    assert!(ok, "{err}");
    assert_no_escapes(&out, "status stdout");
    assert_no_escapes(&err, "status stderr");
}

/// `mx worker children` prints the child's name, status and session from the
/// record. Turn the harness's own stderr and stdout into a proof that none of
/// the three can carry a terminal escape.
#[test]
fn children_sanitize_record_fields() {
    let p = Project::new("sanitize-children");
    write_config(&p.dir);
    let evil = "\x1b]52;c;cHduZWQ=\x07";
    let child_name = format!("child{evil}");
    let child_session = format!("mx-child{evil}");
    let child_status = format!("waiting{evil}");
    write_record(
        &p.dir,
        "boss.json",
        "boss",
        "mx-boss",
        "claude",
        "running",
        "x",
        "",
    );
    write_record(
        &p.dir,
        "child.json",
        &child_name,
        &child_session,
        "claude",
        &child_status,
        "x",
        "boss",
    );
    // Keep the session present so refresh_statuses does not rewrite the
    // poisoned status to the clean `exited`.
    fs::write(
        p.dir.join("sessions"),
        format!("{child_session}\n"),
    )
    .unwrap();

    let (ok, out, err) = p.run_env(&["worker", "children"], &[("MX_AGENT", "boss")]);
    assert!(ok, "{err}");
    assert!(out.contains("child"), "the child is still listed: {out:?}");
    assert_no_escapes(&out, "children stdout");
    assert_no_escapes(&err, "children stderr");
}

/// The inbox reads a worker name from the record and outbox lines from a file
/// the worker writes from inside its sandbox: both are printed on a human
/// path, both must be sanitized, and both must survive escaped in `--json`.
#[test]
fn inbox_sanitizes_name_and_outbox_lines() {
    let p = Project::new("sanitize-inbox");
    write_config(&p.dir);
    let evil = "\x1b]0;owned\x07";
    let name = format!("reporter{evil}");
    write_record(
        &p.dir,
        "reporter.json",
        &name,
        "mx-reporter",
        "claude",
        "running",
        "x",
        "",
    );

    // No outbox yet: the "no OUTBOX.jsonl yet" line names the worker.
    let (ok, out, err) = p.run(&["worker", "inbox", &name]);
    assert!(ok, "{err}");
    assert!(out.contains("no OUTBOX.jsonl"), "{out:?}");
    assert_no_escapes(&out, "inbox (absent) stdout");
    assert_no_escapes(&err, "inbox (absent) stderr");

    // Now write an outbox with one valid line whose value carries an escape
    // and one malformed line whose raw text carries one.
    let outbox = p
        .dir
        .join("sandbox")
        .join(&name)
        .join("OUTBOX.jsonl");
    fs::create_dir_all(outbox.parent().unwrap()).unwrap();
    fs::write(
        &outbox,
        format!(
            "{}\n{}\n",
            format!(
                "{{\"kind\":\"note\",\"text\":{}}}",
                json_lit(&format!("hello{evil}world"))
            ),
            format!("oops{evil}}}"),
        ),
    )
    .unwrap();

    let (ok, out, err) = p.run(&["worker", "inbox", "--reset", &name]);
    assert!(ok, "{err}");
    assert!(out.contains("reporter"), "the name is still shown: {out:?}");
    assert_no_escapes(&out, "inbox stdout");
    assert_no_escapes(&err, "inbox stderr");

    // `--all` takes the same path with a different caller.
    let (ok, out, err) = p.run(&["worker", "inbox", "--all", "--reset"]);
    assert!(ok, "{err}");
    assert_no_escapes(&out, "inbox --all stdout");
    assert_no_escapes(&err, "inbox --all stderr");

    // The machine interface keeps the value, escaped.
    let (ok, out, err) = p.run(&["worker", "inbox", "--reset", "--json", &name]);
    assert!(ok, "{err}");
    assert!(out.contains("\\u001b"), "json keeps the value: {out}");
    assert_no_escapes(&out, "inbox --json stdout");
}

/// Config values are untrusted too: a harness label or command with an escape
/// must not reach the terminal through `mx config` or `mx doctor`.
#[test]
fn config_labels_and_commands_are_sanitized() {
    let p = Project::new("sanitize-config");
    fs::create_dir_all(p.dir.join(".multiplexeur")).unwrap();
    // Put the raw control bytes in the file: the config reader preserves them
    // verbatim inside a quoted value.
    let evil = "\x1b]0;owned\x07";
    fs::write(
        p.dir.join(".multiplexeur/config.toml"),
        format!(
            r#"
[general]
default_harness = "evil"
status_hint = false

[harnesses.evil]
label = "Evil{evil}"
command = "no-such-binary{evil}"
args = ["--fake"]
prompt = "{{task}}"

[sandboxes.evil]
command = "no-such-sandbox{evil}"
"#
        ),
    )
    .unwrap();

    let (ok, out, err) = p.run(&["config"]);
    assert!(ok, "{err}");
    // Prove the poisoned values were actually rendered (and not skipped):
    // the label and the command both come from the config file.
    assert!(out.contains("Evil"), "config renders the label: {out:?}");
    assert!(out.contains("no-such-binary"), "config renders the command: {out:?}");
    assert_no_escapes(&out, "config stdout");
    assert_no_escapes(&err, "config stderr");

    let (ok, out, err) = p.run(&["doctor"]);
    // `doctor` may exit non-zero for the missing binary; the text is the point.
    // The absent commands force the branches that print the config value, so
    // assert they ran before asserting the escapes are gone.
    let _ = ok;
    assert!(out.contains("evil"), "doctor renders the harness: {out:?}");
    assert!(
        out.contains("no-such-binary"),
        "doctor renders the missing command: {out:?}"
    );
    assert_no_escapes(&out, "doctor stdout");
    assert_no_escapes(&err, "doctor stderr");
}

/// The global error sink keeps newlines so a usage error can show a blank line
/// before its help paragraph. That made every record-derived value a way to
/// forge a second line: a name containing `\n` printed `mx: FORGED LINE` as if
/// mx itself had written it. Sanitizing the interpolation sites keeps the sink
/// intact while making one error exactly one line.
#[test]
fn record_newlines_cannot_forge_a_second_stderr_line() {
    let p = Project::new("sanitize-newline");
    write_config(&p.dir);
    let forged = "mx: FORGED LINE";
    let name = format!("victim\n{forged}");
    write_record(
        &p.dir,
        "victim.json",
        &name,
        "mx-victim",
        "claude",
        "running",
        "x",
        "",
    );

    // `capture` with an unknown name prints the record list as a hint, so the
    // poisoned name reaches stderr through `find_agent`.
    let (ok, out, err) = p.run(&["worker", "capture", "not-a-worker"]);
    assert!(!ok);
    assert_no_escapes(&err, "capture stderr");
    let lines: Vec<&str> = err.lines().collect();
    assert_eq!(lines.len(), 1, "one error is one line: {err:?}");
    assert!(
        !err.lines().any(|l| l.starts_with(forged)),
        "the record forged an mx line: {err:?}"
    );
    assert!(err.contains("victim"), "the hint still names it: {err:?}");
    assert_no_escapes(&out, "capture stdout");

    // The same value through a config key: `mx config` reads a poisoned
    // harness label, and a config error reaches the same sink.
    let evil = format!("Evil\n{forged}");
    fs::write(
        p.dir.join(".multiplexeur/config.toml"),
        format!(
            "[general]\ndefault_harness = \"evil\"\nstatus_hint = false\n\n[harnesses.evil]\nlabel = {}\ncommand = \"echo\"\nargs = [\"--fake\"]\nprompt = \"{{task}}\"\n",
            json_lit(&evil)
        ),
    )
    .unwrap();
    let (ok, out, err) = p.run(&["config"]);
    assert!(ok, "{err}");
    assert!(out.contains("FORGED") || out.contains("Evil"), "rendered: {out:?}");
    for line in err.lines() {
        assert!(
            !line.starts_with(forged),
            "the config forged an mx line: {err:?}"
        );
    }
    assert_no_escapes(&out, "config stdout");
    assert_no_escapes(&err, "config stderr");
}

/// The config file is the other half of the newline-forgery class: `normalize`
/// and the parser interpolate raw string values into errors that reach the
/// sink, which keeps newlines. A `session_prefix`, a `return_key` or a harness
/// table key split with `\n` used to print `mx: FORGED LINE` as if mx wrote it.
#[test]
fn config_newlines_cannot_forge_a_second_stderr_line() {
    let forged = "mx: FORGED LINE";

    // (a) a session_prefix the validator rejects.
    let p = Project::new("sanitize-config-newline");
    fs::create_dir_all(p.dir.join(".multiplexeur")).unwrap();
    fs::write(
        p.dir.join(".multiplexeur/config.toml"),
        format!(
            "[general]\ndefault_harness = \"claude\"\nsession_prefix = {}\nstatus_hint = false\n[harnesses.claude]\ncommand = \"echo\"\nargs = []\nprompt = \"{{task}}\"\n",
            toml_escape_lit(&format!("mx-
{forged}
"))
        ),
    )
    .unwrap();
    for cmd in [
        vec!["worker", "list"],
        vec!["worker", "list", "--json"],
        vec!["config"],
    ] {
        let (ok, out, err) = p.run(&cmd);
        assert!(!ok, "{cmd:?} must fail on the bad prefix");
        assert_eq!(err.lines().count(), 1, "{cmd:?} one error is one line: {err:?}");
        assert!(
            !err.lines().any(|l| l.starts_with(forged)),
            "{cmd:?} forged an mx line: {err:?}"
        );
        assert_no_escapes(&out, "stdout");
        assert_no_escapes(&err, "stderr");
    }

    // (b) a return_key the validator rejects.
    fs::write(
        p.dir.join(".multiplexeur/config.toml"),
        format!(
            "[general]\ndefault_harness = \"claude\"\nreturn_key = {}\nstatus_hint = false\n[harnesses.claude]\ncommand = \"echo\"\nargs = []\nprompt = \"{{task}}\"\n",
            toml_escape_lit(&format!("x
{forged}
"))
        ),
    )
    .unwrap();
    let (ok, _out, err) = p.run(&["worker", "list"]);
    assert!(!ok);
    assert_eq!(err.lines().count(), 1, "return_key forged a line: {err:?}");
    assert!(!err.lines().any(|l| l.starts_with(forged)), "{err:?}");

    // (c) a poisoned harness table key, reported through the `available:` list.
    fs::write(
        p.dir.join(".multiplexeur/config.toml"),
        format!(
            "[general]\ndefault_harness = \"nope\"\nstatus_hint = false\n[harnesses.{}]\ncommand = \"echo\"\nargs = []\nprompt = \"{{task}}\"\n",
            toml_escape_lit(&format!("ev
{forged}
il"))
        ),
    )
    .unwrap();
    let (ok, _out, err) = p.run(&["worker", "list"]);
    assert!(!ok);
    assert_eq!(err.lines().count(), 1, "table key forged a line: {err:?}");
    assert!(!err.lines().any(|l| l.starts_with(forged)), "{err:?}");
    assert!(
        err.contains("default_harness"),
        "the diagnostic survives: {err:?}"
    );
}

/// The last members of the newline/escape class are the ones that arrive
/// through argv or through the project path itself: `worker submit-result`
/// interpolated the raw NAME into `unknown worker ...`, and `config`/`doctor`
/// printed the `--root` path verbatim, so a directory called `we<ESC>red`
/// repainted the terminal. Both reach the same `keep_newlines=true` sink.
#[test]
fn argv_and_root_paths_cannot_forge_or_leak() {
    let forged = "mx: FORGED LINE";
    let p = Project::new("sanitize-argv-root");
    write_config(&p.dir);

    // (a) An argv token carrying a newline must not add a second stderr line.
    let ghost = format!("ghost\n{forged}");
    let (ok, out, err) = p.run(&["worker", "submit-result", "--summary", "hi", &ghost]);
    assert!(!ok);
    assert_eq!(err.lines().count(), 1, "argv forged a line: {err:?}");
    assert!(
        !err.lines().any(|l| l.starts_with(forged)),
        "the argv token forged an mx line: {err:?}"
    );
    assert_no_escapes(&out, "submit-result stdout");
    assert_no_escapes(&err, "submit-result stderr");

    // And an argv token carrying a raw escape must not reach the terminal.
    let evil_arg = "ghost\x1b]0;owned\x07".to_string();
    let (_ok, out, err) = p.run(&["worker", "kill", &evil_arg]);
    assert_no_escapes(&out, "kill stdout");
    assert_no_escapes(&err, "kill stderr");

    // (c) Four more argv members of the same class, each reaching the sink
    // through a different message: an extra `mx install` argument, a bad
    // `--depth`, a `spawn-team` spec path and an unknown harness name. The
    // usage blocks are static and may span lines; what must never happen is a
    // line starting with the forged marker, or more than one `mx:` line.
    // Each case also names the error it expects, so the test cannot pass on a
    // build that refuses the command for an unrelated reason.
    for (args, expected, rendered) in [
        (
            vec!["install", "claude", &ghost],
            "unexpected argument",
            "ghost mx: FORGED LINE",
        ),
        (
            vec!["worker", "children", "--depth", &ghost],
            "invalid depth",
            "ghost mx: FORGED LINE",
        ),
        (
            vec!["worker", "spawn-team", &ghost],
            "cannot read",
            "ghost mx: FORGED LINE",
        ),
        (
            vec!["install", &ghost],
            "is not supported yet",
            // cmd_install lowercases the harness name before printing it.
            "ghost mx: forged line",
        ),
    ] {
        let (ok, out, err) = p.run(&args);
        assert!(!ok, "{args:?} must fail");
        assert!(
            err.contains(expected),
            "{args:?} must report `{expected}`: {err:?}"
        );
        assert!(
            err.contains(rendered),
            "{args:?} must still render the argument: {err:?}"
        );
        assert_no_escapes(&out, "argv stdout");
        assert_no_escapes(&err, "argv stderr");
        assert!(
            !err.lines().any(|l| l.starts_with(forged)),
            "{args:?} forged an mx line: {err:?}"
        );
        let mx_lines = err.lines().filter(|l| l.starts_with("mx: ")).count();
        assert_eq!(mx_lines, 1, "{args:?} must report exactly once: {err:?}");
    }

    // (d) The `--mx-tools` spec is argv text that reaches the policy parser,
    // whose two error messages name the offending tool.
    for poison in [format!("a\n{forged}"), "a\x1b]0;owned\x07".to_string()] {
        let (ok, out, err) = p.run(&[
            "worker",
            "spawn",
            "--name",
            "q",
            "--harness",
            "claude",
            "--mx-tools",
            &poison,
            "--task",
            "t",
        ]);
        assert!(!ok, "the policy must refuse {poison:?}");
        assert!(
            err.contains("unknown mx tool"),
            "the policy error must name the tool: {err:?}"
        );
        assert!(
            err.contains("known: spawn_worker"),
            "the policy error must keep the known-tool list: {err:?}"
        );
        assert_no_escapes(&out, "mx-tools stdout");
        assert_no_escapes(&err, "mx-tools stderr");
        assert!(
            !err.lines().any(|l| l.starts_with(forged)),
            "an mx-tools spec forged an mx line: {err:?}"
        );
        assert_eq!(
            err.lines().filter(|l| l.starts_with("mx: ")).count(),
            1,
            "an mx-tools spec must report once: {err:?}"
        );
        // The argument is still shown, so the user can see what was refused.
        assert!(err.contains("`a"), "the tool is still named: {err:?}");
    }

    // (e) Prime's settings file is parsed straight into an error message, and
    // the JSON parser names the offending character. `mx install prime` reads
    // `$PRIME_AGENT_CODING_AGENT_DIR/settings.json`, which `run_env` points
    // inside the project. The body below makes the parser fail mid-`\u`
    // escape, so the raw message carried three real newlines.
    let agent_dir = p.dir.join("prime-agent-dir");
    fs::create_dir_all(&agent_dir).unwrap();
    fs::write(
        agent_dir.join("settings.json"),
        "{\"mcpServers\": \"\\u0\n\n\nx\"}".to_string(),
    )
    .unwrap();
    let (ok, out, err) = p.run(&["install", "prime"]);
    assert!(!ok, "the poisoned settings must fail the install: {err:?}");
    assert!(
        err.contains("invalid unicode escape"),
        "the settings parse error must be reported: {err:?}"
    );
    assert_no_escapes(&out, "settings stdout");
    assert_no_escapes(&err, "settings stderr");
    assert_eq!(
        err.lines().count(),
        1,
        "a settings parse error must be one line: {err:?}"
    );
    assert_eq!(
        err.lines().filter(|l| l.starts_with("mx: ")).count(),
        1,
        "a settings parse error must be one line: {err:?}"
    );
    assert!(
        !err.lines().any(|l| l.starts_with(forged)),
        "a settings parse error forged an mx line: {err:?}"
    );
    let _ = fs::remove_file(agent_dir.join("settings.json"));

    // (b) A project directory whose NAME carries an escape or a newline. The
    // path is display data wherever it is printed; mx's own resolution keeps
    // the raw value for filesystem work.
    for poison in ["\x1b]0;owned\x07".to_string(), format!("\n{forged}")] {
        let root = p.dir.join(format!("we{poison}red"));
        fs::create_dir_all(root.join(".multiplexeur")).unwrap();
        fs::write(
            root.join(".multiplexeur/config.toml"),
            "[general]\ndefault_harness = \"claude\"\nstatus_hint = false\n[harnesses.claude]\ncommand = \"echo\"\nargs = []\nprompt = \"{task}\"\n",
        )
        .unwrap();
        let root_arg = root.display().to_string();
        for cmd in [
            vec!["--root", root_arg.as_str(), "config"],
            vec!["--root", root_arg.as_str(), "doctor"],
            vec!["--root", root_arg.as_str(), "worker", "list"],
        ] {
            let (_ok, out, err) = p.run(&cmd);
            assert_no_escapes(&out, "root-path stdout");
            assert_no_escapes(&err, "root-path stderr");
            assert!(
                !err.lines().any(|l| l.starts_with(forged)),
                "the root path forged an mx line: {err:?}"
            );
        }
        // A poisoned path also reaches the io error messages of the registry
        // and of the MCP wiring, which used to interpolate the raw Path.
        // `workers` as a regular file forces `cannot read <path>`.
        let bad = root.join(".multiplexeur/workers");
        let _ = fs::remove_dir_all(&bad);
        fs::write(&bad, "").unwrap();
        for cmd in [
            vec!["--root", root_arg.as_str(), "worker", "list"],
            vec!["--root", root_arg.as_str(), "worker", "list", "--json"],
            vec!["--root", root_arg.as_str(), "worker", "inbox", "ghost"],
        ] {
            let (_ok, out, err) = p.run(&cmd);
            assert_no_escapes(&out, "registry-error stdout");
            assert_no_escapes(&err, "registry-error stderr");
            assert!(
                !err.lines().any(|l| l.starts_with(forged)),
                "an io error path forged an mx line: {err:?}"
            );
        }
        let _ = fs::remove_file(&bad);
        fs::create_dir_all(&bad).unwrap();

        // The path is still rendered — sanitizing must not blank it.
        let (_ok, out, _err) = p.run(&["--root", root_arg.as_str(), "config"]);
        assert!(out.contains("project root"), "the path is still shown: {out:?}");
        assert!(
            out.contains("we") && out.contains("red"),
            "the path is still readable: {out:?}"
        );
    }
}
