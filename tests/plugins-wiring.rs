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