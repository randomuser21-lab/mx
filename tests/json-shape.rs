//! Every `--json` output is JSON.
//!
//! The rest of the suite asserts on substrings (`out.contains("\"name\":\"x\"")`),
//! which cannot tell a well-shaped document from one whose key moved into a
//! string or whose task contains an unescaped quote: a key that lands inside a
//! string still "contains" it. These tests parse. They do not pin every field —
//! they pin the floor, which is that a consumer's JSON parser would read the
//! bytes at all.

mod common;

use common::*;

/// Read the JSON of one command and return it, asserting it is well formed.
fn json_of(p: &Project, what: &str, args: &[&str]) -> String {
    let (ok, out, err) = p.run(args);
    assert!(ok, "{what}: {err}");
    assert_json_wellformed(what, &out);
    out
}

#[test]
fn the_listing_outputs_are_json() {
    let p = Project::new("json-list");
    write_config(&p.dir);
    spawn_one(&p, "alpha");
    let list = json_of(&p, "worker list --json", &["worker", "list", "--json"]);
    assert!(list.trim_start().starts_with('['), "{list}");
    // A task with a quote, a backslash and a newline is the case a substring
    // assertion cannot police.
    let (ok, _, err) = p.run(&[
        "worker", "spawn", "--name", "quoted", "--task", "say \"hi\" \\ ok\nnext",
    ]);
    assert!(ok, "{err}");
    let list = json_of(&p, "worker list --json (quoted task)", &["worker", "list", "--json"]);
    assert!(list.contains("quoted"), "{list}");
    // `worker status` answers in prose; the machine copy of one record is the
    // one-record listing.
    json_of(&p, "worker list --name --json", &["worker", "list", "--name", "alpha", "--json"]);
    // An empty listing is a document too: `[]`, not nothing and not `{}`.
    let p2 = Project::new("json-empty");
    write_config(&p2.dir);
    let empty = json_of(&p2, "worker list --json (empty)", &["worker", "list", "--json"]);
    assert_eq!(empty.trim(), "[]");
}

#[test]
fn the_team_and_inbox_outputs_are_json() {
    let p = Project::new("json-team");
    write_config(&p.dir);
    let spec = p.dir.join("t.json");
    std::fs::write(
        &spec,
        r#"{"objective": "release", "workers": [{"name": "alpha", "task": "x"}, {"name": "beta", "task": "y"}]}"#,
    )
    .unwrap();
    let (ok, out, err) = p.run(&["worker", "spawn-team", "--file", spec.to_str().unwrap()]);
    assert!(ok, "{err}\n{out}");
    // The team report is its own JSON document, warnings included.
    assert_json_wellformed("spawn-team report", &out);
    json_of(&p, "worker list -O --json", &[
        "worker", "list", "--objective", "release", "--json",
    ]);
    json_of(&p, "objective list --json", &["objective", "list", "--json"]);
    json_of(&p, "worker inbox --json", &["worker", "inbox", "alpha", "--json"]);
    json_of(&p, "worker children --json", &["worker", "children", "alpha", "--json"]);
}

#[test]
fn the_observation_outputs_are_json() {
    let p = Project::new("json-observe");
    write_config(&p.dir);
    spawn_one(&p, "alpha");
    // `acquire --ttl` *holds* the token for that long (that is what a lock is
    // for), so the TTL is kept short: the point here is a taken lock's JSON,
    // not the holding.
    let (ok, _out, err) = p.run(&["lock", "acquire", "build", "--owner", "me", "--ttl", "1"]);
    assert!(ok, "{err}");
    json_of(&p, "lock status --json", &["lock", "status", "build", "--json"]);
    json_of(&p, "feedback list --json", &["feedback", "list", "--json"]);
    let (ok, out, err) = p.run(&["worker", "messages", "alpha", "--json"]);
    eprintln!("messages: {ok} {err}");
    assert_json_wellformed("worker messages --json", &out);
    // `doctor` and `config` have no `--json`: their answers are prose about the
    // environment, and a machine reading is not what they are for. Pinned so a
    // flag added there without a document here is a deliberate choice.
    for args in [vec!["doctor", "--json"], vec!["config", "--json"]] {
        let (ok, _out, err) = p.run(&args);
        assert!(!ok, "{}: gained a --json nobody shaped", args.join(" "));
        assert!(err.contains("unexpected argument"), "{err}");
    }
}

#[test]
fn the_documents_are_json() {
    let p = Project::new("json-docs");
    write_config(&p.dir);
    // An objective document is the shared plan every worker reads; its JSON is
    // the machine copy of that prose.
    let (ok, _out, err) = p.run(&["objective", "write", "release", "ship it"]);
    assert!(ok, "{err}");
    json_of(&p, "objective list --json", &["objective", "list", "--json"]);
    // `show` prints the document itself, which is Markdown by design: its
    // answer is the file, not a projection of it.
    let (ok, out, err) = p.run(&["objective", "show", "release"]);
    assert!(ok, "{err}");
    assert!(out.contains("ship it"), "{out}");
}

/// The empty case is where a `--json` output breaks most often: a table with no
/// rows prints a sentence, and the `--json` sibling printed `{}` or nothing at
/// all while every test used a project with workers in it.
#[test]
fn every_empty_answer_is_still_json() {
    let p = Project::new("json-empty-answers");
    write_config(&p.dir);
    for (what, args) in [
        ("worker list --json", vec!["worker", "list", "--json"]),
        ("objective list --json", vec!["objective", "list", "--json"]),
        ("feedback list --json", vec!["feedback", "list", "--json"]),
    ] {
        let (ok, out, err) = p.run(&args);
        assert!(ok, "{what}: {err}");
        assert_json_wellformed(what, &out);
        assert_eq!(out.trim(), "[]", "{what} on an empty project: {out}");
    }
}
