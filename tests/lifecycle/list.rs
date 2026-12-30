use crate::common::*;
use std::fs;

#[test]
fn list_json_exposes_the_parent_tree_shape() {
    let p = Project::new("json-parent");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "lead", "--task", "x"]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run_env(
        &["worker", "spawn", "--name", "child", "--task", "y"],
        &[
            ("MX_AGENT", "lead"),
            ("MX_PROJECT", p.dir.to_str().unwrap()),
        ],
    );
    assert!(ok, "{err}");
    let (ok, json, err) = p.run(&["worker", "list", "--json"]);
    assert!(ok, "{err}");
    assert_json_wellformed("worker list --json", &json);
    assert!(json.contains("\"parent\":\"lead\""), "{json}");
    assert!(json.contains("\"depth\":1"), "{json}");
    assert!(json.contains("\"socket\":"), "{json}");
}

#[test]
fn worker_children_returns_only_direct_children() {
    let p = Project::new("children");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "lead", "--task", "x"]);
    assert!(ok, "{err}");
    let lead = [("MX_AGENT", "lead")];
    let (ok, _, err) = p.run_env(
        &["worker", "spawn", "--name", "child", "--task", "y"],
        &lead,
    );
    assert!(ok, "{err}");
    let child = [("MX_AGENT", "child"), ("MX_PARENT", "lead")];
    let (ok, _, err) = p.run_env(
        &["worker", "spawn", "--name", "grand", "--task", "z"],
        &child,
    );
    assert!(ok, "{err}");
    let (ok, json, err) = p.run_env(&["worker", "children", "--json"], &lead);
    assert!(ok, "{err}");
    assert!(json.contains("\"name\":\"child\""), "{json}");
    assert!(!json.contains("\"name\":\"grand\""), "{json}");
    // There is no tool allowlist left to gate `children`, so the same read
    // answers for a worker as for the orchestrator.
    let (ok, _, err) = p.run_env(&["worker", "children"], &[("MX_AGENT", "child")]);
    assert!(ok, "{err}");
}

/// `mx worker children` took no name, so the only parent it could ever list
/// was the caller's: a human at the orchestrator prompt had no way to ask for
/// another worker's subtree. The name is optional and the default is still
/// the caller.
#[test]
fn worker_children_named_parent_reaches_a_grandchild() {
    let p = Project::new("children-named");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "lead", "--task", "x"]);
    assert!(ok, "{err}");
    let lead = [("MX_AGENT", "lead")];
    let (ok, _, err) = p.run_env(
        &["worker", "spawn", "--name", "child", "--task", "y"],
        &lead,
    );
    assert!(ok, "{err}");
    let child = [("MX_AGENT", "child"), ("MX_PARENT", "lead")];
    let (ok, _, err) = p.run_env(
        &["worker", "spawn", "--name", "grand", "--task", "z"],
        &child,
    );
    assert!(ok, "{err}");

    // From the orchestrator: no MX_AGENT to infer, the name carries the read.
    let (ok, json, err) = p.run(&["worker", "children", "lead", "--json", "--depth", "2"]);
    assert!(ok, "{err}");
    assert!(json.contains("\"name\":\"child\""), "{json}");
    assert!(json.contains("\"name\":\"grand\""), "{json}");

    // One hop is still the direct children.
    let (ok, json, err) = p.run(&["worker", "children", "lead", "--json"]);
    assert!(ok, "{err}");
    assert!(json.contains("\"name\":\"child\""), "{json}");
    assert!(!json.contains("\"name\":\"grand\""), "{json}");

    // The human form takes the name too.
    let (ok, out, err) = p.run(&["worker", "children", "lead", "--depth", "2"]);
    assert!(ok, "{err}");
    assert!(out.contains("grand"), "{out}");

    // A name nobody owns is a typo, not an empty tree.
    let (ok, _, err) = p.run(&["worker", "children", "nobody"]);
    assert!(!ok);
    assert!(err.contains("unknown worker `nobody`"), "{err}");

    // One name only, and the usage line says so.
    let (ok, _, err) = p.run(&["worker", "children", "lead", "child"]);
    assert!(!ok);
    assert!(err.contains("mx worker children [NAME]"), "{err}");

    // Without a name and without an identity the old error stays.
    let (ok, _, err) = p.run(&["worker", "children"]);
    assert!(!ok);
    assert!(err.contains("needs MX_AGENT or MX_WORKER"), "{err}");
}

/// A moved project keeps its workers in reach: they are listed and closed by the
/// old path, `doctor` names it, and nothing starts there.
#[test]
fn a_project_whose_folder_is_gone_is_still_listed_and_closed() {
    let p = Project::new("moved");
    let old = p.dir.join("old");
    fs::create_dir(&old).unwrap();
    write_config(&p.dir);
    let config = state_dir(&p.dir).join("config.toml");
    let here = state_dir_in(&p.dir.join("state-home"), &old);
    fs::create_dir_all(&here).unwrap();
    fs::copy(config, here.join("config.toml")).unwrap();
    let old_arg = old.canonicalize().unwrap().display().to_string();
    let run = |args: &[&str]| p.run(&[&["--root", old_arg.as_str()], args].concat());
    let (ok, _, err) = run(&["worker", "spawn", "--name", "w", "--task", "x"]);
    assert!(ok, "{err}");
    fs::rename(&old, p.dir.join("new")).unwrap();

    let (_, out, err) = p.run(&["doctor"]);
    assert!(
        out.contains(&format!("{old_arg} no longer exists")),
        "{out}{err}"
    );
    let (ok, out, err) = run(&["worker", "list"]);
    assert!(ok, "{err}");
    assert!(out.contains('w'), "{out}");
    let (ok, _, err) = run(&["worker", "spawn", "--name", "v", "--task", "x"]);
    assert!(!ok);
    assert!(err.contains("cannot access"), "{err}");
    let (ok, _, err) = run(&["worker", "kill", "w", "--forget"]);
    assert!(ok, "{err}");
    let (_, out, _) = p.run(&["doctor"]);
    assert!(!out.contains("no longer exists"), "{out}");
    assert!(!old.exists(), "the old folder came back");
}

/// CLI-06: `mx worker children NAME` from inside a worker may only name
/// itself or a descendant -- a parent, a sibling or any other subtree is
/// outside its scope. The orchestrator (no caller identity) still names
/// anyone.
#[test]
fn worker_children_named_parent_is_scoped_to_the_caller_subtree() {
    let p = Project::new("children-scope");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "lead", "--task", "x"]);
    assert!(ok, "{err}");
    let lead = [("MX_AGENT", "lead")];
    let (ok, _, err) = p.run_env(
        &["worker", "spawn", "--name", "child", "--task", "y"],
        &lead,
    );
    assert!(ok, "{err}");

    // The child naming its own parent is outside its subtree.
    let (ok, _, err) = p.run_env(&["worker", "children", "lead"], &[("MX_AGENT", "child")]);
    assert!(!ok, "a worker listed a parent outside its subtree");
    assert!(err.contains("outside your subtree"), "{err}");
    assert!(err.contains("lead"), "{err}");

    // The lead naming its descendant is in scope (an empty tree is fine).
    let (ok, json, err) = p.run_env(&["worker", "children", "child", "--json"], &lead);
    assert!(ok, "{err}");
    assert!(json.contains("[]"), "{json}");

    // The orchestrator names anyone, as before.
    let (ok, json, err) = p.run(&["worker", "children", "lead", "--json"]);
    assert!(ok, "{err}");
    assert!(json.contains("\"name\":\"child\""), "{json}");
}

/// P2-8 (legacy socket): a record written before per-project sockets
/// carries `socket: ""`. Every tmux call for it must drive the server
/// the same way `Tmux::for_record` resolves it: `-L default`, never a
/// bare argv that would land on a different (unnamed) server and read
/// the worker as gone.
#[test]
fn legacy_socket_record_drives_the_default_socket_explicitly() {
    let p = Project::new("legacy-socket");
    write_config(&p.dir);
    write_record(
        &p.dir, "old.json", "old", "mx-old", "claude", "waiting", "x", "",
    );
    // The legacy server holds the session: a capture that answered "no
    // session" would prove the call landed somewhere else.
    fs::write(p.dir.join("sessions"), "mx-old\n").unwrap();
    let (ok, out, err) = p.run(&["worker", "capture", "old"]);
    assert!(ok, "{err}");
    let _ = out;
    let timeline = p.timeline();
    assert!(
        timeline
            .lines()
            .any(|l| l.starts_with("tmux -L default ") && l.contains("has-session")),
        "the legacy record's tmux calls must carry `-L default`: {timeline}"
    );
}

/// P2-10 (defensive sweep parsing): a tmux that drops columns — the fake's
/// `MX_FAKE_LIST_PANES_TRUNCATED`, or an older tmux missing `pane_id` —
/// must still yield the session with defaults, never a misparse that
/// flips a live worker to `exited`. Combined with `MX_FAKE_PANE_DEAD`
/// the dead flag must still be read from its true column position.
#[test]
fn list_sweep_survives_a_truncated_row_and_still_reads_pane_dead() {
    let p = Project::new("sweep-truncated");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "w", "--task", "x"]);
    assert!(ok, "{err}");
    // A truncated sweep row (session column only) leaves the worker as
    // it stands: no pane detail, no exit synthesis.
    let (ok, out, err) = p.run_env(
        &["worker", "list"],
        &[("MX_FAKE_LIST_PANES_TRUNCATED", "1")],
    );
    assert!(ok, "{err}");
    assert!(out.contains("w "), "{out}");
    // A full-width row that reports dead=1 flips a running worker to
    // exited: the flag must ride the true column, not a positional
    // guess off a truncated row.
    let dead = [("MX_FAKE_PANE_DEAD", "1"), ("MX_FAKE_NO_PANE_ID", "1")];
    let (ok, out, err) = p.run_env(&["worker", "list"], &dead);
    assert!(ok, "{err}");
    assert!(
        out.contains("exited"),
        "a dead pane must be visible in the listing: {out}"
    );
    let (_, json, _) = p.run_env(&["worker", "list", "--json"], &dead);
    assert!(json.contains("\"status\":\"exited\""), "{json}");
}

/// One record read lives in the listing now: `list --name` filters, and the
/// three empty answers stay distinct — "no workers yet", "no worker matches
/// --objective X" (which used to say "No workers yet" while five ran, and
/// pointed at `spawn` instead of the typo), and "unknown worker" for a name.
#[test]
fn list_filters_and_says_which_filter_matched_nothing() {
    let p = Project::new("list-name");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["log", "--path"]);
    assert!(ok, "{err}");

    // Empty project: the original line, and only for an empty project.
    let (_, out, _) = p.run(&["worker", "list"]);
    assert!(out.contains("No workers yet"), "{out}");
    let (ok, _, err) = p.run(&["worker", "list", "--name", "ghost"]);
    assert!(!ok, "an unknown name is a typo, not an empty list");
    assert!(err.contains("unknown worker `ghost`"), "{err}");

    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "alpha", "--task", "x"]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "beta", "--task", "y"]);
    assert!(ok, "{err}");

    // --name is the one-record read (the read half of `worker status`).
    let (ok, out, err) = p.run(&["worker", "list", "--name", "alpha"]);
    assert!(ok, "{err}");
    assert!(out.contains("alpha"), "{out}");
    assert!(!out.contains("beta"), "{out}");
    let (ok, out, err) = p.run(&["worker", "list", "--name", "alpha", "--json"]);
    assert!(ok, "{err}");
    assert!(out.contains("\"name\":\"alpha\""), "{out}");
    assert!(!out.contains("\"name\":\"beta\""), "{out}");

    // A filter that matches nothing says so, and names the filter.
    let (ok, out, err) = p.run(&["worker", "list", "--objective", "nope"]);
    assert!(ok, "{err}");
    assert!(
        out.contains("No worker matches --objective `nope`"),
        "{out}"
    );
    assert!(!out.contains("No workers yet"), "{out}");
}
