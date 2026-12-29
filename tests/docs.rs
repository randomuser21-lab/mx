//! `mx docs`: the project documentation, compiled into the binary.
//!
//! A worker launched by mx sees only mx. The docs used to be a tree in whichever
//! checkout the binary was built from, so an agent in another project had no
//! path to them; these tests pin that the text answers from a bare directory,
//! that every advertised topic exists, and that a wrong topic is refused with
//! the list rather than an empty page.

mod common;

use common::*;

/// The project the docs print in must not need one: no config, no state
/// directory, no checkout. `Project::new` gives a directory with a fake tmux on
/// PATH and nothing else.
#[test]
fn docs_answer_with_no_config_and_no_state() {
    let p = Project::new("docs-bare");
    assert!(!state_dir(&p.dir).exists(), "fixture must start empty");
    let (ok, out, err) = p.run(&["docs"]);
    assert!(ok, "{err}");
    // The default topic is the agents guide, and it says which file it is.
    assert!(out.contains("docs/agent-tools.md"), "{out}");
    assert!(out.contains("mx worker spawn"), "{out}");
    // The same command is reachable as the flag a prompt can teach.
    let (ok, flag_out, err) = p.run(&["--docs"]);
    assert!(ok, "{err}");
    assert_eq!(flag_out, out, "`mx --docs` and `mx docs` differ");
}

/// Every topic the page advertises resolves, and `all` concatenates them.
#[test]
fn every_advertised_topic_resolves() {
    let p = Project::new("docs-topics");
    for (topic, needle) in [
        ("agents", "docs/agent-tools.md"),
        ("architecture", "docs/architecture.md"),
        ("dev-workflow", "docs/dev-workflow.md"),
        ("sharp-edges", "docs/sharp-edges.md"),
    ] {
        let (ok, out, err) = p.run(&["docs", topic]);
        assert!(ok, "{topic}: {err}");
        assert!(out.contains(needle), "{topic}: {out}");
    }
    // Aliases are the same text.
    let (ok, alias, err) = p.run(&["docs", "arch"]);
    assert!(ok, "{err}");
    let (ok, full, err) = p.run(&["docs", "architecture"]);
    assert!(ok, "{err}");
    assert_eq!(alias, full);

    let (ok, all, err) = p.run(&["docs", "all"]);
    assert!(ok, "{err}");
    for needle in ["docs/agent-tools.md", "docs/architecture.md"] {
        assert!(all.contains(needle), "{needle} missing from `docs all`");
    }

    let (ok, list, err) = p.run(&["docs", "list"]);
    assert!(ok, "{err}");
    for topic in ["agents", "architecture", "dev-workflow", "sharp-edges"] {
        assert!(list.contains(topic), "{topic} missing from the index");
    }
}

/// A topic nobody has is refused with the list, and a second word is a usage
/// error: the command is meant to be safe to teach blind.
#[test]
fn a_wrong_topic_is_refused_with_the_list() {
    let p = Project::new("docs-refuse");
    let (ok, out, err) = p.run(&["docs", "nope"]);
    assert!(!ok);
    assert!(err.contains("no doc topic `nope`"), "{err}");
    assert!(
        err.contains("architecture"),
        "the list is the answer: {err}"
    );
    assert!(out.is_empty(), "{out}");

    let (ok, _, err) = p.run(&["docs", "agents", "extra"]);
    assert!(!ok);
    assert!(err.contains("mx docs takes one topic"), "{err}");
}
