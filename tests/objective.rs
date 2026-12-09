mod common;

use common::*;
#[test]
fn spawn_records_the_objective_and_passes_it_in_the_brief() {
    let p = Project::new("objective-brief");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&[
        "objective",
        "write",
        "De-risk mx",
        "Goal: simplify worker communication.",
        "Acceptance: forge test green.",
    ]);
    assert!(ok, "{err}");
    assert!(p.dir.join(".mx/objectives/de-risk-mx.md").is_file());

    // A second write refuses to clobber, and --force replaces.
    let (ok, _, err) = p.run(&["objective", "write", "de-risk-mx", "nope"]);
    assert!(!ok);
    assert!(err.contains("--force"), "{err}");
    let (ok, _, err) = p.run(&[
        "objective",
        "write",
        "de-risk-mx",
        "Goal: the replacement.",
        "--force",
    ]);
    assert!(ok, "{err}");
    let (ok, shown, err) = p.run(&["objective", "show", "de-risk-mx"]);
    assert!(ok, "{err}");
    assert!(shown.contains("Goal: the replacement."), "{shown}");

    // The spelling of --objective does not matter: both fold to one slug.
    for (i, spelling) in ["de-risk-mx", "De-risk mx"].iter().enumerate() {
        let (ok, _, err) = p.run(&[
            "worker",
            "spawn",
            "--name",
            format!("team-{i}").as_str(),
            "--task",
            "work",
            "--objective",
            spelling,
        ]);
        assert!(ok, "{err}");
    }
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(json.contains("\"objective\":\"de-risk-mx\""), "{json}");
    assert!(!json.contains("\"objective\":\"\""), "{json}");

    // The brief the harness received carries the shared text.
    let logged = p.logged();
    assert!(
        logged.contains("You share the objective `de-risk-mx`"),
        "{logged}"
    );
    assert!(logged.contains("Goal: the replacement."), "{logged}");

    // A worker without --objective keeps an empty slug and an unbranded brief.
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "loner", "--task", "work"]);
    assert!(ok, "{err}");
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    let loner = json.split("\"name\":\"loner\"").nth(1).unwrap();
    assert!(loner.contains("\"objective\":\"\""), "{json}");

    // Filtering by objective keeps exactly its team.
    let (_, filtered, _) = p.run(&["worker", "list", "--objective", "De-risk mx", "--json"]);
    assert!(filtered.contains("\"name\":\"team-0\""), "{filtered}");
    assert!(filtered.contains("\"name\":\"team-1\""), "{filtered}");
    assert!(!filtered.contains("\"name\":\"loner\""), "{filtered}");
}

/// An objective nobody wrote down still binds its workers: the record carries
/// the slug, and the brief says the document is missing instead of failing the
/// spawn. `mx objective list` names those workers so the count is honest.
#[test]
fn an_unwritten_objective_is_recorded_and_reported() {
    let p = Project::new("objective-missing");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "ghost",
        "--task",
        "work",
        "--objective",
        "never-written",
    ]);
    assert!(ok, "{err}");
    assert!(p.logged().contains("not written yet"), "{}", p.logged());
    let (ok, listed, err) = p.run(&["objective", "list"]);
    assert!(ok, "{err}");
    assert!(
        listed.contains("workers with no document: never-written"),
        "{listed}"
    );
    // show names the path it looked for instead of pretending it exists.
    let (ok, _, err) = p.run(&["objective", "show", "never-written"]);
    assert!(!ok);
    assert!(err.contains("no objective named"), "{err}");
}

/// `mx objective write --stdin` takes the text from a pipe, and `rm` removes
/// the document while the workers that carry the slug keep running.
#[test]
fn objective_write_reads_stdin_and_rm_keeps_workers() {
    let p = Project::new("objective-stdin");
    write_config(&p.dir);
    let (ok, _, err) = p.run_stdin(
        &["objective", "write", "piped", "--stdin"],
        "line one\nline two\n",
        &[],
    );
    assert!(ok, "{err}");
    let (ok, shown, err) = p.run(&["objective", "show", "piped"]);
    assert!(ok, "{err}");
    assert!(shown.contains("line two"), "{shown}");
    let (ok, _, err) = p.run(&["objective", "rm", "piped"]);
    assert!(ok, "{err}");
    assert!(!p.dir.join(".mx/objectives/piped.md").is_file());
    let (ok, _, err) = p.run(&["objective", "rm", "piped"]);
    assert!(!ok);
    assert!(err.contains("no objective named"), "{err}");
}

/// The shared objective belongs to the orchestrator. A restricted worker holds
/// `spawn_worker` in this test and still cannot rewrite the document its team
/// read: a goal that moves under the workers is worse than no goal.
#[test]
fn a_restricted_worker_cannot_write_the_shared_objective() {
    let p = Project::new("objective-locked");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "writer", "--task", "x"]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "locked",
        "--task",
        "y",
        "--mx-tools",
        "spawn_worker,message_parent",
    ]);
    assert!(ok, "{err}");
    // The orchestrator (no caller identity) may write it.
    let (ok, out, err) = p.run(&["objective", "write", "shared", "the goal"]);
    assert!(ok, "{err}");
    assert!(out.contains("shared"), "{out}");
    let env = [("MX_AGENT", "locked"), ("MX_PARENT", "writer")];
    let (ok, _, err) = p.run_env(&["objective", "write", "shared", "moved"], &env);
    assert!(!ok, "a restricted worker rewrote the objective");
    assert!(err.contains("not allowed: mx objective write"), "{err}");
    let (ok, _, err) = p.run_env(&["objective", "rm", "shared"], &env);
    assert!(!ok, "{err}");
    // The document is untouched and still readable by the worker.
    let (ok, shown, err) = p.run_env(&["objective", "show", "shared"], &env);
    assert!(ok, "{err}");
    assert!(shown.contains("the goal"), "{shown}");
}

/// CLI-02 strict tails: a surplus positional is refused *before* anything
/// happens, so `objective rm a b` cannot silently delete `a`.
#[test]
fn objective_rm_show_and_list_refuse_surplus_arguments() {
    let p = Project::new("objective-strict");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["objective", "write", "goal-a", "the goal"]);
    assert!(ok, "{err}");

    let (ok, _, err) = p.run(&["objective", "rm", "goal-a", "goal-b"]);
    assert!(!ok, "rm with a surplus argument must be refused");
    assert!(err.contains("unexpected argument `goal-b`"), "{err}");
    assert!(err.contains("usage: mx objective rm NAME"), "{err}");
    assert!(
        p.dir.join(".mx/objectives/goal-a.md").is_file(),
        "goal-a was deleted despite the refusal"
    );

    let (ok, _, err) = p.run(&["objective", "show", "goal-a", "extra"]);
    assert!(!ok);
    assert!(err.contains("unexpected argument `extra`"), "{err}");

    let (ok, _, err) = p.run(&["objective", "list", "extra"]);
    assert!(!ok);
    assert!(err.contains("unexpected argument `extra`"), "{err}");

    // A clean rm still works afterwards.
    let (ok, _, err) = p.run(&["objective", "rm", "goal-a"]);
    assert!(ok, "{err}");
    assert!(!p.dir.join(".mx/objectives/goal-a.md").exists());
}

/// CLI-03: --root written *after* the command is a global option for
/// objective (its tail holds no free queue), not part of the name.
#[test]
fn objective_accepts_root_after_the_command() {
    let p = Project::new("objective-root-after");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["objective", "write", "goal-r", "rooted goal"]);
    assert!(ok, "{err}");
    let root = p.dir.to_str().unwrap();
    let (ok, shown, err) = p.run(&["objective", "show", "--root", root, "goal-r"]);
    assert!(ok, "{err}");
    assert!(shown.contains("rooted goal"), "{shown}");
    let (ok, listed, err) = p.run(&["objective", "list", "--root", root]);
    assert!(ok, "{err}");
    assert!(listed.contains("goal-r"), "{listed}");
}
