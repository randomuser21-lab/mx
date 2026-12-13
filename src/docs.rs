//! `mx docs`: the project documentation, compiled into the binary.
//!
//! A worker launched by mx sees none of this repository. The files under
//! `docs/` are a tree in whichever checkout mx was built from, and a worker
//! running in another project has no path to them — so the one thing every
//! agent needs (how mx behaves, what the module map is, where the sharp edges
//! are) was reachable only by someone who already knew where to look.
//!
//! Baked in with `include_str!`, the same text answers from any project, before
//! the config loads, with no working directory and no network. `mx docs` prints
//! the operational guide; `mx docs TOPIC` prints one of the others; the brief
//! tells every worker the command exists.
//!
//! The texts are the tracked files, not copies: `src/doc_refs.rs` and the help
//! tests scan those files, so a doc that is baked in is the same doc the
//! repository maintains.

use crate::util;

struct Doc {
    /// Spelling after `mx docs`.
    topic: &'static str,
    /// Other accepted spellings.
    aliases: &'static [&'static str],
    /// The path the text came from, printed as the section heading.
    file: &'static str,
    /// One line for the index.
    summary: &'static str,
    text: &'static str,
}

/// The docs, in reading order. `agents` is the default: it is the guide a
/// worker needs to use mx at all.
const DOCS: &[Doc] = &[
    Doc {
        topic: "agents",
        aliases: &["agent-tools", "agent", "tools"],
        file: "docs/agent-tools.md",
        summary: "how to drive mx: every command, the channels, the contracts",
        text: include_str!("../docs/agent-tools.md"),
    },
    Doc {
        topic: "architecture",
        aliases: &["arch", "modules", "map"],
        file: "docs/architecture.md",
        summary: "the module map, the data flow and where to change what",
        text: include_str!("../docs/architecture.md"),
    },
    Doc {
        topic: "dev-workflow",
        aliases: &["workflow", "dev", "contributing"],
        file: "docs/dev-workflow.md",
        summary: "the feature loop: worktree, forge, tests, cleanup",
        text: include_str!("../docs/dev-workflow.md"),
    },
    Doc {
        topic: "sharp-edges",
        aliases: &["edges", "traps", "gotchas"],
        file: "docs/sharp-edges.md",
        summary: "the invariants that bite: tmux, statuses, slugs, placeholders",
        text: include_str!("../docs/sharp-edges.md"),
    },
];

/// The topic `mx docs` prints when none is named: the one an agent needs.
const DEFAULT_TOPIC: &str = "agents";

fn lookup(word: &str) -> Option<&'static Doc> {
    let word = word.trim().to_ascii_lowercase();
    DOCS.iter()
        .find(|doc| doc.topic == word || doc.aliases.contains(&word.as_str()))
}

/// The index: one line per topic, then how to print one. Kept short on
/// purpose — it is the answer to "what can I read", not the reading itself.
fn print_index() {
    println!("mx docs — the project documentation, compiled into this binary\n");
    for doc in DOCS {
        let marker = if doc.topic == DEFAULT_TOPIC { " (default)" } else { "" };
        println!("  {:<14} {}{}", doc.topic, doc.summary, marker);
    }
    println!("\ntopics: {}", topics_line());
    println!("  mx docs            print the agents guide ({DEFAULT_TOPIC})");
    println!("  mx docs TOPIC      print one topic");
    println!("  mx docs all        print every topic");
}

fn topics_line() -> String {
    DOCS.iter()
        .map(|doc| doc.topic)
        .collect::<Vec<_>>()
        .join(" | ")
}

fn print_doc(doc: &Doc) {
    println!("----- {} -----\n", doc.file);
    print!("{}", doc.text);
    // The files end with a newline; a `mx docs all` join needs one anyway, and
    // printing one that is already there would be a blank line only when the
    // file lost its trailing newline.
    if !doc.text.ends_with('\n') {
        println!();
    }
}

/// `mx docs [TOPIC|all]`, and `mx --docs` with the same arguments.
///
/// One positional, no options: the whole point is a command an agent can be
/// told to run blind. An unknown topic answers with the topic list instead of
/// printing nothing.
pub(crate) fn run(args: &[String]) -> Result<i32, String> {
    // `mx --docs` is the documented spelling (the brief teaches it); `mx docs
    // --docs` is the same request, so the flag is accepted and skipped rather
    // than answered with a usage error.
    let args: Vec<String> = args
        .iter()
        .filter(|arg| arg.as_str() != "--docs")
        .cloned()
        .collect();
    let args = args.as_slice();
    if args.len() > 1 {
        return Err(format!(
            "mx docs takes one topic, not `{}`\n\n  usage: mx docs [{}|all]",
            util::display_safe(&args.join(" "), false),
            topics_line()
        ));
    }
    let Some(word) = args.first() else {
        if let Some(doc) = lookup(DEFAULT_TOPIC) {
            print_doc(doc);
        }
        return Ok(0);
    };
    match word.as_str() {
        "all" | "*" => {
            for (index, doc) in DOCS.iter().enumerate() {
                if index > 0 {
                    println!();
                }
                print_doc(doc);
            }
            Ok(0)
        }
        "list" | "--list" | "-l" => {
            print_index();
            Ok(0)
        }
        other => match lookup(other) {
            Some(doc) => {
                print_doc(doc);
                Ok(0)
            }
            None => Err(format!(
                "no doc topic `{}`\n\n  topics: {}\n  mx docs list   one line per topic",
                util::display_safe(other, false),
                topics_line()
            )),
        },
    }
}

/// The topic list, for the pages that advertise the command.
pub(crate) fn topic_names() -> String {
    topics_line()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every topic resolves to itself and to each of its aliases, and the
    /// default exists: a brief that tells an agent to run `mx docs` must not
    /// answer with an error.
    #[test]
    fn every_topic_and_alias_resolves() {
        assert!(lookup(DEFAULT_TOPIC).is_some());
        for doc in DOCS {
            assert_eq!(lookup(doc.topic).map(|d| d.topic), Some(doc.topic));
            for alias in doc.aliases {
                assert_eq!(
                    lookup(alias).map(|d| d.topic),
                    Some(doc.topic),
                    "alias `{alias}`"
                );
            }
            // The heading names a file that is actually the text baked in.
            let path = concat!(env!("CARGO_MANIFEST_DIR"), "/");
            let on_disk = std::fs::read_to_string(format!("{path}{}", doc.file))
                .unwrap_or_else(|e| panic!("{}: {e}", doc.file));
            assert_eq!(
                on_disk, doc.text,
                "{} is baked in but does not match the file",
                doc.file
            );
        }
    }
}
