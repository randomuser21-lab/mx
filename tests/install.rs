mod common;

use common::*;
use std::fs;

/// `mx install <harness>` wires nothing but the project instructions: a worker
/// is controlled through the CLI, so no harness gets a config file any more.
/// Each case names the instructions file its harness reads, which is also the
/// only path the install reports after its summary line.
#[test]
fn install_writes_only_the_instruction_block() {
    let cases = [
        ("claude", "CLAUDE.md"),
        ("codex", "AGENTS.md"),
        ("freebuff", "AGENTS.md"),
        ("freepi", "AGENTS.md"),
        ("omp", "AGENTS.md"),
        ("opencode", "AGENTS.md"),
        ("pi", "AGENTS.md"),
        ("unharnessed", "AGENTS.md"),
    ];
    // Config files an install could plausibly write, none of which may exist
    // afterwards: a worker is wired per launch, never through a file mx drops
    // into the project.
    let configs = [
        ".unharnessed/settings.json",
        ".opencode/opencode.json",
        "opencode.json",
    ];
    for (harness, instructions) in cases {
        let p = Project::new(&format!("inst-only-{harness}"));
        let home = p.dir.join("home");
        fs::create_dir_all(&home).unwrap();
        let codex_home = p.dir.join("codex-home");
        let home_s = home.to_str().unwrap().to_string();
        let codex_s = codex_home.to_str().unwrap().to_string();
        let (ok, out, err) = p.run_env(
            &["install", harness],
            &[("HOME", &home_s), ("CODEX_HOME", &codex_s)],
        );
        assert!(ok, "[{harness}] install failed: {err}");
        assert!(
            out.contains(&format!("{harness} integration installed")),
            "[{harness}] no install summary: {out}"
        );

        // The instructions file is the whole install, and the report says so:
        // exactly one path line, and it is that file.
        let file = p.dir.join(instructions);
        let text = fs::read_to_string(&file)
            .unwrap_or_else(|e| panic!("[{harness}] {}: {e}", file.display()));
        assert!(text.contains("<!-- mx:begin -->"), "[{harness}]: {text}");
        assert!(text.contains("<!-- mx:end -->"), "[{harness}]: {text}");
        let printed: Vec<&str> = out.lines().filter(|l| l.starts_with("  /")).collect();
        assert_eq!(printed.len(), 1, "[{harness}] reported files: {out}");
        assert!(
            printed[0].trim_end().ends_with(instructions),
            "[{harness}] reported {printed:?}, not {instructions}"
        );

        for rel in configs {
            assert!(!p.dir.join(rel).exists(), "[{harness}] install wrote {rel}");
        }
        // Codex's global config is shared by every session on the machine, so
        // an install must not create one either.
        assert!(
            !codex_home.join("config.toml").exists(),
            "[{harness}] install wrote the global codex config"
        );
    }
}

/// A config mx cannot read is never replaced by a minimal document: the old
/// `unwrap_or_default()` turned an I/O or UTF-8 error into an empty file, and
/// the write that followed dropped what the user had. The one file an install
/// still merges into is the project instructions, so an unreadable `CLAUDE.md`
/// must fail the install and leave it untouched.
#[test]
fn install_claude_keeps_an_unreadable_claude_md() {
    let p = Project::new("inst-claude-utf8");
    write_config(&p.dir);
    let file = p.dir.join("CLAUDE.md");
    fs::write(&file, b"\xff\xfe not utf8\n").unwrap();
    let before = fs::read(&file).unwrap();
    let (ok, _out, err) = p.run(&["install", "claude"]);
    assert!(
        !ok,
        "an unreadable instructions file must fail the install: {err}"
    );
    assert_eq!(fs::read(&file).unwrap(), before, "the file was overwritten");
}

/// The instructions file belongs to the project: an install merges its one
/// marked block into whatever is already there, and a second install updates
/// that block instead of stacking a copy or dropping the user's text.
#[test]
fn install_keeps_existing_instructions_and_updates_the_block_once() {
    let p = Project::new("inst-agents-merge");
    let file = p.dir.join("AGENTS.md");
    let house = "# House rules\n\nRun the linter.\n";
    fs::write(&file, house).unwrap();

    let (ok, _out, err) = p.run(&["install", "pi"]);
    assert!(ok, "{err}");
    let text = fs::read_to_string(&file).unwrap();
    assert!(text.starts_with(house), "{text}");
    assert!(text.contains("<!-- mx:begin -->"), "{text}");
    assert!(text.contains("<!-- mx:end -->"), "{text}");

    let (ok, _out, err) = p.run(&["install", "pi"]);
    assert!(ok, "{err}");
    let again = fs::read_to_string(&file).unwrap();
    assert_eq!(again, text, "a second install changed the file");
    assert_eq!(again.matches("<!-- mx:begin -->").count(), 1, "{again}");
    assert_eq!(again.matches("<!-- mx:end -->").count(), 1, "{again}");
}

/// A harness mx does not know is refused, and the refusal writes nothing: a
/// silent success would leave a project believing it was wired.
#[test]
fn install_rejects_an_unknown_harness() {
    let p = Project::new("inst-unknown");
    let (ok, _out, err) = p.run(&["install", "nosuchharness"]);
    assert!(!ok, "an unknown harness must fail the install: {err}");
    assert!(err.contains("not supported yet"), "{err}");
    assert!(!p.dir.join("AGENTS.md").exists(), "{}", p.dir.display());
    assert!(!p.dir.join("CLAUDE.md").exists(), "{}", p.dir.display());
}

/// A spawn wires nothing into the project either: mx registers no server and
/// installs no extension, so the per-worker wiring is argv and environment
/// only.
#[test]
fn spawn_writes_no_harness_config_into_the_project() {
    let p = Project::new("spawn-no-config");
    write_omp_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "fresh", "--task", "x"]);
    assert!(ok, "{err}");
    for rel in [
        ".unharnessed/settings.json",
        ".opencode/opencode.json",
        "opencode.json",
    ] {
        assert!(!p.dir.join(rel).exists(), "a spawn wrote {rel}");
    }
}

#[test]
fn freepi_spawn_types_the_task_and_resumes_the_conversation() {
    let p = Project::new("freepi-spawn");
    p.fake_bin("npx");
    // The default config, so the shipped command and resume flag are pinned.
    let home = p.dir.join("home");
    fs::create_dir_all(&home).unwrap();
    let home_s = home.to_str().unwrap().to_string();
    let task = "summarise the parser";
    let (ok, _, err) = p.run_env(
        &[
            "worker",
            "spawn",
            "--name",
            "alpha",
            "--harness",
            "freepi",
            "--task",
            task,
        ],
        &[("HOME", &home_s)],
    );
    assert!(ok, "{err}");

    let command = respawn_commands(&p.logged()).pop().unwrap();
    // free-pi is started through npx, and no prompt is appended to argv.
    assert!(command.contains("npx"), "{command}");
    assert!(command.contains("-y free-pi-cli@latest"), "{command}");
    assert!(!command.contains(task), "{command}");
    // free-pi exits on `-e`, so no extension argument may be invented.
    assert!(!command.contains(" -e "), "{command}");
    // mx wires nothing into free-pi any more, so the spawn writes no config
    // file and no trust entry.
    assert!(
        !home.join(".free-pi/agent/trust.json").exists(),
        "{}",
        home.display()
    );

    let sends = sent_texts(&p);
    assert!(sends.contains(task), "{sends}");
    // free-pi is typed as one literal line, never as a *bracketed* paste (that
    // wedged its editor), and gets a burst of Enters: it drops the first one
    // after painting its TUI. The brief plus the task is already over the
    // 4000-byte threshold for one `send-keys` command, so the text travels
    // through a tmux buffer - pasted literally, with no bracketed markers.
    assert!(!p.logged().contains("paste-buffer -d -p"), "{}", p.logged());
    let enters = p
        .logged()
        .lines()
        .filter(|line| line.ends_with("Enter"))
        .count();
    assert!(enters >= 3, "expected a burst of Enters, saw {enters}");
    // free-pi warns about modified Enter keys when tmux has extended-keys
    // off, so the option is enabled for its pane before the burst.
    assert!(
        p.logged()
            .lines()
            .any(|line| line.contains("extended-keys on")),
        "{}",
        p.logged()
    );

    // A resume reuses the saved conversation: `--continue` in argv and no
    // second copy of the task typed into the pane.
    let (ok, _, err) = p.run_env(&["worker", "restart", "alpha"], &[("HOME", &home_s)]);
    assert!(ok, "{err}");
    let command = respawn_commands(&p.logged()).pop().unwrap();
    assert!(command.contains("--continue"), "{command}");
    assert_eq!(
        sent_texts(&p).matches(task).count(),
        1,
        "{}",
        sent_texts(&p)
    );
    let (_, json, _) = p.run_env(&["worker", "list", "--json"], &[("HOME", &home_s)]);
    // The record keeps the original task for the dashboard, but a resumed
    // worker starts waiting: its conversation already has the prompt.
    assert!(json.contains(task), "{json}");
    assert!(json.contains("\"status\":\"waiting\""), "{json}");
}

/// A task too long for one tmux client command must still reach the pane.
///
/// `send-keys -l -- <text>` is a single tmux request, and the server rejects
/// one that does not fit its message size with `command too long` (measured:
/// a 16336-byte payload passes on tmux 3.5a, 16337 fails). Before the fix the
/// spawn typed the whole one-line payload that way, tmux refused it, and only
/// a warning went to stderr: the worker sat at its prompt with no task.
#[test]
fn freepi_spawn_pastes_a_task_too_long_for_one_send_keys() {
    let p = Project::new("freepi-big-task");
    p.fake_bin("npx");
    let home = p.dir.join("home");
    fs::create_dir_all(&home).unwrap();
    let home_s = home.to_str().unwrap().to_string();
    // One line, well past the 4000-byte `SEND_KEYS_MAX_BYTES` threshold and
    // past the size tmux refuses as well.
    let task = format!("big {} tailmarker", "payload-".repeat(1800));
    assert!(task.len() > 9000, "{} bytes", task.len());
    let (ok, out, err) = p.run_env(
        &[
            "worker",
            "spawn",
            "--name",
            "alpha",
            "--harness",
            "freepi",
            "--task",
            &task,
        ],
        &[("HOME", &home_s)],
    );
    assert!(ok, "{err}");
    assert!(!err.contains("could not type the task"), "{err}");
    assert!(!out.contains("could not type the task"), "{out}");

    let log = p.logged();
    // Nothing that large travels as one `send-keys` payload ...
    assert!(
        !log.lines()
            .any(|l| l.starts_with("send-keys") && l.contains("payload-payload-")),
        "an oversized payload still went through send-keys:\n{log}"
    );
    // ... it is pasted through a tmux buffer instead, without the bracketed
    // markers free-pi's editor cannot finish.
    let paste = log
        .lines()
        .find(|l| l.starts_with("paste-buffer"))
        .unwrap_or_else(|| panic!("no paste-buffer call:\n{log}"));
    assert!(
        !paste.contains(" -p "),
        "single-line text must not be bracketed: {paste}"
    );
    let buffers = fs::read_to_string(p.dir.join("buffers.log")).unwrap_or_default();
    assert!(
        buffers.len() >= task.len(),
        "buffer holds {} bytes",
        buffers.len()
    );
    assert!(
        buffers.contains("tailmarker"),
        "the whole task must reach the buffer"
    );
}

/// The delivery failure must reach the operator, not only a log line: the
/// spawn exits non-zero, keeps the worker and says how to send the task again,
/// and the project log records it as an error, so a worker that never got its
/// task is not reported as a clean launch.
#[test]
fn a_task_that_cannot_be_typed_is_reported_and_logged() {
    let p = Project::new("freepi-typing-fails");
    p.fake_bin("npx");
    let home = p.dir.join("home");
    fs::create_dir_all(&home).unwrap();
    let home_s = home.to_str().unwrap().to_string();
    // The spawn is the first command in this project, and `log::init` binds to
    // the project's state directory only when it already exists.
    fs::create_dir_all(state_dir(&p.dir)).unwrap();
    let task = format!("big {} tailmarker", "payload-".repeat(1800));
    let (ok, _out, err) = p.run_env(
        &[
            "worker",
            "spawn",
            "--name",
            "alpha",
            "--harness",
            "freepi",
            "--task",
            &task,
        ],
        &[("HOME", &home_s), ("MX_FAKE_LOAD_BUFFER_FAIL", "1")],
    );
    assert!(!ok, "a task that was never typed must not exit 0: {err}");
    assert!(err.contains("could not type the task"), "{err}");
    assert!(err.contains("mx worker send alpha"), "{err}");
    let (ok, out, err) = p.run_env(&["worker", "list", "--json"], &[("HOME", &home_s)]);
    assert!(ok, "{err}");
    assert!(out.contains("\"name\":\"alpha\""), "{out}");
    let log = fs::read_to_string(state_dir(&p.dir).join("mx.log")).unwrap_or_default();
    assert!(log.contains("could not type the task"), "{log}");
    assert!(
        log.contains("error"),
        "the failure must be logged as an error: {log}"
    );
}

/// `OpenCode` takes the brief and the task in `--prompt` (with a stable
/// `--session`) so nothing is typed into the composer, and the spawn writes no
/// config file for it: the TUI gets no server entry, so it is controlled
/// through the CLI like every other worker.
#[test]
fn opencode_spawn_passes_the_task_in_argv_and_writes_no_config() {
    let p = Project::new("opencode-spawn");
    p.fake_bin("opencode");
    let task = "repair the parser";
    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "oc",
        "--harness",
        "opencode",
        "--task",
        task,
    ]);
    assert!(ok, "{err}");

    // The brief and the task ride together in `--prompt`, and `--session` pins
    // the conversation, before it; the fake tmux logs the
    // whole respawn command line. The brief is multi-line, so that command
    // wraps across log lines: assert the contiguous spans in the full log
    // instead of one physical line. `--prompt 'You can use the mx system` can
    // only come from the launch argv (the `MX_BRIEF` env copy has no
    // `--prompt` prefix), and `Your first task:` exists only in this
    // template, never in the bare brief.
    let logged = p.logged();
    // Since TST-01 the fake tmux logs argv shell-quoted (the whole launch
    // command is one quoted chunk: embedded quotes become `'\''` and
    // newlines become `\n`). Undo that quoting before matching the brief
    // spans, or every assertion below looks for the pre-TST-01 raw format.
    let normalized = logged.replace("'\\''", "'").replace("\\n", "\n");
    let command = respawn_commands(&logged).pop().unwrap();
    assert!(command.contains("--prompt"), "{command}");
    assert!(!command.contains(" --model "), "{command}");
    let brief_at = normalized
        .find("--prompt 'You can use the mx system")
        .unwrap_or_else(|| panic!("brief not in --prompt argv: {logged}"));
    let task_at = normalized
        .find(&format!("Your first task:\n{task}"))
        .unwrap_or_else(|| panic!("task not after the brief label: {logged}"));
    assert!(brief_at < task_at, "{logged}");
    assert!(normalized.contains("--session ses_oc-"), "{logged}");

    // Nothing is typed into the pane: no bracketed paste, no `send-keys` payload.
    let sends = sent_texts(&p);
    assert!(!sends.contains(task), "{sends}");
    assert!(!logged.contains("paste-buffer"), "{logged}");

    // No config file is written, in the project or in the worker's own
    // highest-precedence location.
    assert!(!p.dir.join(".opencode/opencode.json").exists());
    assert!(!p.dir.join("opencode.json").exists());
}

/// `OpenCode` discovers configuration by walking up from the directory it
/// starts in, so a worker started with `-d DIR` in another tree must leave no
/// config behind either — there is none to write, and an empty one would only
/// hide that mx wires nothing into the TUI.
#[test]
fn opencode_worker_in_another_directory_writes_no_config() {
    let p = Project::new("opencode-dir");
    p.fake_bin("opencode");
    let other = p.dir.join("elsewhere");
    fs::create_dir_all(&other).unwrap();
    let dir = other.to_str().unwrap();
    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "oc",
        "--harness",
        "opencode",
        "--task",
        "x",
        "-d",
        dir,
    ]);
    assert!(ok, "{err}");
    // Neither the worker's directory nor the project root gets a config file.
    assert!(!other.join(".opencode/opencode.json").exists());
    assert!(!p.dir.join(".opencode/opencode.json").exists());
    assert!(!p.dir.join("opencode.json").exists());
}

/// The static `install --help` page states the file-only contract: an agent can
/// discover where the block goes without loading config, and the page does not
/// pretend there is a per-harness integration to install.
#[test]
fn install_help_states_the_file_only_contract() {
    let p = Project::new("install-help");
    let (ok, out, err) = p.run(&["install", "--help"]);
    assert!(ok, "{err}");
    assert!(out.contains("mx install [HARNESS]"), "{out}");
    assert!(out.contains("AGENTS.md"), "AGENTS.md missing from:\n{out}");
    assert!(out.contains("CLAUDE.md"), "CLAUDE.md missing from:\n{out}");
    // The one harness whose file differs is named with it.
    assert!(out.contains("mx install claude"), "{out}");
    // Nothing is installed per harness any more, so the full list belongs on
    // the spawn page, not here.
    for harness in ["freebuff", "freepi", "opencode", "unharnessed"] {
        assert!(!out.contains(harness), "{harness} is still listed:\n{out}");
    }
}

/// A worker of this harness passes the task positionally, and a restart resumes
/// the per-worker session directory with --continue without retyping the task.
/// mx bakes no identity into a settings file: the CLI verbs carry the identity
/// of the caller.
#[test]
fn unharnessed_spawn_resumes_its_session() {
    let p = Project::new("unharnessed-spawn");
    p.fake_bin("unharnessed");
    // The brief is multi-line and rides in argv for this harness; the fake
    // tmux logs a command per line, so the brief is disabled here to keep the
    // task on the same logged line. The default config is otherwise used.
    fs::create_dir_all(state_dir(&p.dir)).unwrap();
    fs::write(
        state_dir(&p.dir).join("config.toml"),
        "[general]\nbrief = false\n",
    )
    .unwrap();
    let task = "tune the scheduler";
    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "uh",
        "--harness",
        "unharnessed",
        "--task",
        task,
    ]);
    assert!(ok, "{err}");

    let command = respawn_commands(&p.logged()).pop().unwrap();
    assert!(command.contains("unharnessed"), "{command}");
    // The task rides in argv, and a fresh launch carries no --continue.
    assert!(command.contains(task), "{command}");
    assert!(command.contains("--session-dir"), "{command}");
    assert!(!command.contains("--continue"), "{command}");

    // No settings file is written for the harness, in the project or for the
    // worker: mx wires nothing into it.
    assert!(!p.dir.join(".unharnessed/settings.json").exists());

    // A restart resumes the worker's own session and does not retype the task.
    let (ok, _, err) = p.run(&["worker", "restart", "uh"]);
    assert!(ok, "{err}");
    let command = respawn_commands(&p.logged()).pop().unwrap();
    assert!(command.contains("--continue"), "{command}");
    // The task is argv-delivered, so nothing is ever typed into the pane; the
    // resume replaces the prompt with --continue and re-sends no task.
    assert!(!command.contains(task), "{command}");
    assert_eq!(
        sent_texts(&p).matches(task).count(),
        0,
        "{}",
        sent_texts(&p)
    );
}

/// `mx init` repairs an invalid config by backing it up first. When the copy
/// fails it must abort before the overwrite: swallowing the error and printing
/// `backup: <path>` would destroy the user's broken file and name a backup that
/// does not exist.
#[test]
fn init_keeps_invalid_config_when_backup_copy_fails() {
    let p = Project::new("init-backup-fail");
    fs::create_dir_all(state_dir(&p.dir)).unwrap();
    let config = state_dir(&p.dir).join("config.toml");
    // A directory cannot be read (EISDIR), the cheapest portable way to force a
    // copy error without touching permissions. An occupied backup name is not
    // one any more: init picks the next free name.
    fs::create_dir_all(&config).unwrap();

    let (ok, out, err) = p.run(&["init"]);
    assert!(!ok, "a failed backup must fail init: {out}");
    assert!(
        out.contains("cannot back up") || err.contains("cannot back up"),
        "the failure must be reported: {out} {err}"
    );
    assert!(
        config.is_dir(),
        "the invalid config was replaced despite the failed backup"
    );
    assert!(
        !out.contains("backup: "),
        "a false backup path was printed: {out}"
    );
}

/// The default repair path is unchanged: a valid copy is made and the fresh
/// config is written, with the backup path reported.
#[test]
fn init_backs_up_invalid_config_on_copy_success() {
    let p = Project::new("init-backup-ok");
    fs::create_dir_all(state_dir(&p.dir)).unwrap();
    let config = state_dir(&p.dir).join("config.toml");
    let broken = "not valid toml [[[\n";
    fs::write(&config, broken).unwrap();

    let (ok, out, err) = p.run(&["init"]);
    assert!(ok, "{err}");
    let backup = state_dir(&p.dir).join("config.toml.invalid");
    assert_eq!(fs::read_to_string(&backup).unwrap(), broken);
    assert!(out.contains("backup: "), "{out}");
    assert_ne!(fs::read_to_string(&config).unwrap(), broken);

    // A second repair keeps the first backup.
    fs::write(&config, "[broken again\n").unwrap();
    let (ok, out, err) = p.run(&["init"]);
    assert!(ok, "{err}");
    assert_eq!(fs::read_to_string(&backup).unwrap(), broken);
    let second = state_dir(&p.dir).join("config.toml.invalid.1");
    assert_eq!(fs::read_to_string(&second).unwrap(), "[broken again\n");
    assert!(out.contains("config.toml.invalid.1"), "{out}");
}

/// A broken *global* config says nothing about the project file: `init` must
/// leave a good one alone and say what is really broken, and `mx config` must
/// not advise `init` for it.
#[test]
fn a_broken_global_config_never_costs_the_project_file() {
    let p = Project::new("init-global-broken");
    fs::create_dir_all(state_dir(&p.dir)).unwrap();
    let config = state_dir(&p.dir).join("config.toml");
    let good = "[general]\nsession_prefix = \"mine-\"\n";
    fs::write(&config, good).unwrap();
    let xdg = p.dir.join("xdg");
    let global = xdg.join("mx/config.toml");
    fs::create_dir_all(global.parent().unwrap()).unwrap();
    fs::write(&global, "[general\n").unwrap();
    let envs = [("XDG_CONFIG_HOME", xdg.to_str().unwrap())];
    let global = global.display().to_string();

    let (ok, out, err) = p.run_env(&["init"], &envs);
    assert!(!ok, "the config still does not load: {out}");
    assert!(err.contains("does not repair it"), "{err}");
    assert!(err.contains(&global), "{err}");
    assert_eq!(fs::read_to_string(&config).unwrap(), good);
    assert!(!state_dir(&p.dir).join("config.toml.invalid").exists());

    let (ok, out, _) = p.run_env(&["config"], &envs);
    assert!(!ok);
    assert!(out.contains(&format!("fix {global} by hand")), "{out}");
    assert!(!out.contains("or run `mx init`"), "{out}");
}

/// There is nothing harness-specific to install any more, so the harness
/// argument only picks the file: bare `mx install` writes AGENTS.md, the one
/// every built-in but Claude Code reads, and says where CLAUDE.md comes from.
#[test]
fn install_with_no_harness_writes_agents_md() {
    let p = Project::new("inst-bare");
    let (ok, out, err) = p.run(&["install"]);
    assert!(ok, "{err}");
    let text = fs::read_to_string(p.dir.join("AGENTS.md")).unwrap();
    assert!(text.contains("<!-- mx:begin -->"), "{text}");
    assert!(!p.dir.join("CLAUDE.md").exists(), "no second file");
    assert!(out.contains("mx install claude"), "{out}");
    // Every built-in's file is a field on its spec, so the mapping cannot drift
    // from the harness it belongs to.
    let (ok, out, err) = p.run(&["install", "claude"]);
    assert!(ok, "{err}");
    assert!(p.dir.join("CLAUDE.md").is_file());
    assert!(out.contains("CLAUDE.md"), "{out}");
}
