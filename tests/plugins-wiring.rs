mod common;

use common::*;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// Install a harmless executable named `name` into the project, which
/// `Project::run` puts first on PATH, so a spawn passes its binary check
/// without the real harness.
fn install_fake_bin(p: &Project, name: &str) {
    let bin = p.dir.join(name);
    fs::write(&bin, "#!/bin/sh\nexit 0\n").unwrap();
    let mut perms = fs::metadata(&bin).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&bin, perms).unwrap();
}

/// Write `<root>/.mx/plugins/<name>/plugin.toml`, creating the directories.
fn write_plugin(root: &Path, name: &str, body: &str) {
    let folder = root.join(".mx/plugins").join(name);
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("plugin.toml"), body).unwrap();
}

/// The wiring file path `claude_setup` hands to the launch, read back from the
/// argv the fake tmux recorded.
fn claude_wiring_path(log: &str) -> PathBuf {
    let pos = log
        .find("--mcp-config=")
        .unwrap_or_else(|| panic!("no --mcp-config in:\n{log}"));
    let rest = &log[pos + "--mcp-config=".len()..];
    PathBuf::from(rest.split_whitespace().next().unwrap())
}

/// A `tool` plugin named after the harness, with `mcp = "claude"` and an
/// `[hooks.mcp]` that logs its invocation and answers the one-line protocol,
/// produces the same wiring as `claude_setup` and runs the hook.
#[test]
fn mcp_hook_selects_claude_wiring_and_runs() {
    let p = Project::new("wiring-mcp");
    install_fake_bin(&p, "claude");
    let hook_log = p.dir.join("hook.log");
    // A script file, not an inline argv: the JSON reply carries quotes that
    // would break the TOML subset's string parsing.
    let hook = p.dir.join("mcp-hook.sh");
    fs::write(
        &hook,
        format!(
            "#!/bin/sh\necho called >> {}\ncat >/dev/null\nprintf '%s\\n' '{{\"ok\":true,\"args\":[]}}'\n",
            shell_quote(&hook_log.display().to_string())
        ),
    )
    .unwrap();
    let mut perms = fs::metadata(&hook).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&hook, perms).unwrap();
    write_plugin(
        &p.dir,
        "claude",
        &format!(
            "name = \"claude\"\nkind = \"tool\"\ndescription = \"wiring\"\ncommand = [\"true\"]\nmcp = \"claude\"\n\n[hooks.mcp]\nmcp = [\"{}\"]\n",
            hook.display()
        ),
    );

    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "w1",
        "--harness",
        "claude",
        "--task",
        "wiring-task",
    ]);
    assert!(ok, "{err}");

    // The hook ran.
    let hook = fs::read_to_string(&hook_log).unwrap_or_default();
    assert!(hook.contains("called"), "hook did not run: {hook:?}");

    // The wiring is exactly what `claude_setup` writes: a per-worker
    // `--mcp-config` file carrying the mx server.
    let wiring = claude_wiring_path(&p.logged());
    assert!(wiring.exists(), "wiring file missing: {}", wiring.display());
    let text = fs::read_to_string(&wiring).unwrap();
    assert!(text.contains("mcpServers"), "{text}");
    assert!(text.contains("\"mx\""), "{text}");
}

/// A plugin whose `mcp` hook refuses (exit 3) must not leave the base wiring
/// behind: `remove_base_wiring` deletes the `--mcp-config` file the launch
/// would have used. A control spawn first learns the path from the fake tmux
/// log; the refused spawn must make that same file disappear.
#[test]
fn mcp_hook_refusal_removes_claude_wiring() {
    let p = Project::new("wiring-mcp-refuse");
    install_fake_bin(&p, "claude");
    let refuse = p.dir.join("refuse");
    let hook = p.dir.join("mcp-hook.sh");
    fs::write(
        &hook,
        format!(
            "#!/bin/sh\ncat >/dev/null\nif [ -f {refuse} ]; then exit 3; fi\nprintf '%s\\n' '{{\"ok\":true,\"args\":[]}}'\n",
            refuse = shell_quote(&refuse.display().to_string()),
        ),
    )
    .unwrap();
    let mut perms = fs::metadata(&hook).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&hook, perms).unwrap();
    write_plugin(
        &p.dir,
        "claude",
        &format!(
            "name = \"claude\"\nkind = \"tool\"\ndescription = \"wiring\"\ncommand = [\"true\"]\nmcp = \"claude\"\n\n[hooks.mcp]\nmcp = [\"{}\"]\n",
            hook.display()
        ),
    );

    // Control spawn: the hook accepts, the launch records the wiring path.
    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "w1",
        "--harness",
        "claude",
        "--task",
        "wiring-task",
    ]);
    assert!(ok, "{err}");
    let wiring = claude_wiring_path(&p.logged());
    assert!(
        wiring.exists(),
        "control wiring file missing: {}",
        wiring.display()
    );

    // Free the name so the refused spawn reuses the same deterministic path.
    let (ok, _, err) = p.run(&["worker", "kill", "w1", "--forget"]);
    assert!(ok, "{err}");

    // Now the hook refuses: the spawn fails and the wiring is cleaned up.
    fs::write(&refuse, "1").unwrap();
    let (ok, _, _err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "w1",
        "--harness",
        "claude",
        "--task",
        "wiring-task",
    ]);
    assert!(!ok, "a refused mcp hook must fail the spawn, got success");
    assert!(
        !wiring.exists(),
        "refused hook left the wiring file: {}",
        wiring.display()
    );
}

/// Same guarantee for a `prime`-based hook (no `mcp` key, so the base is the
/// built-in `prime_setup`): the base wiring is Prime's user-level
/// `settings.json`, and a refused hook must remove it.
#[test]
fn mcp_hook_refusal_removes_prime_settings() {
    let mut p = Project::new("wiring-prime-refuse");
    write_prime_config(&p.dir);
    // The fake daemon does not write transcripts; a resident session fixture
    // lets the control spawn run the way the other prime tests do.
    fs::write(p.dir.join("sess-1.jsonl"), "{}").unwrap();
    let created = now_rfc3339();
    let sessions = format!(
        r#"{{"sessions":[{}]}}"#,
        prime_session("sess-1", &p.dir, &created, "idle")
    );
    p.with_prime(&sessions, &sessions);
    let settings = p.dir.join("prime-agent-dir").join("settings.json");

    let refuse = p.dir.join("refuse");
    let hook = p.dir.join("mcp-hook.sh");
    fs::write(
        &hook,
        format!(
            "#!/bin/sh\ncat >/dev/null\nif [ -f {refuse} ]; then exit 3; fi\nprintf '%s\\n' '{{\"ok\":true,\"args\":[]}}'\n",
            refuse = shell_quote(&refuse.display().to_string()),
        ),
    )
    .unwrap();
    let mut perms = fs::metadata(&hook).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&hook, perms).unwrap();
    write_plugin(
        &p.dir,
        "prime",
        &format!(
            "name = \"prime\"\nkind = \"tool\"\ndescription = \"wiring\"\ncommand = [\"true\"]\n\n[hooks.mcp]\nmcp = [\"{}\"]\n",
            hook.display()
        ),
    );

    // Control spawn: the hook accepts and Prime's settings gain the mx server.
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "w1", "--task", "x"]);
    assert!(ok, "{err}");
    assert!(
        settings.exists(),
        "control settings file missing: {}",
        settings.display()
    );

    // The refused spawn must remove it.
    fs::write(&refuse, "1").unwrap();
    let (ok, _, _err) = p.run(&["worker", "spawn", "--name", "w2", "--task", "x"]);
    assert!(!ok, "a refused mcp hook must fail the spawn, got success");
    assert!(
        !settings.exists(),
        "refused hook left Prime settings: {}",
        settings.display()
    );
}

/// A plugin named after the harness with an `[hooks.install]` runs it instead
/// of the built-in wiring, and `mx install <harness>` still exits 0.
#[test]
fn install_hook_runs_and_succeeds() {
    let p = Project::new("wiring-install");
    let marker = p.dir.join("installed.marker");
    let script = format!("touch {}", shell_quote(&marker.display().to_string()));
    write_plugin(
        &p.dir,
        "omp",
        &format!(
            "name = \"omp\"\nkind = \"tool\"\ndescription = \"install\"\ncommand = [\"true\"]\n\n[hooks.install]\ninstall = [\"sh\", \"-c\", \"{script}\"]\n"
        ),
    );

    let (ok, out, err) = p.run(&["install", "omp"]);
    assert!(ok, "{err}");
    assert!(
        out.contains("install hook ran"),
        "the install hook must be reported as run, not as files:\n{out}"
    );
    assert!(marker.exists(), "install hook did not create the marker");
}

/// Without a plugin, `mx install` keeps its built-in behaviour: the OMP
/// extension is still written where a plain session discovers it.
#[test]
fn install_without_a_plugin_is_unchanged() {
    let p = Project::new("wiring-plain");
    write_config(&p.dir);

    let (ok, _, err) = p.run(&["install", "omp"]);
    assert!(ok, "{err}");
    assert!(
        p.dir.join(".omp/extensions/mx-omp.ts").exists(),
        "built-in install no longer writes the extension"
    );
}