//! The command surface against itself: every verb the index advertises refuses
//! a flag nobody declared.
//!
//! Each command parses its own flags, so "unknown flags are refused" is a
//! property of a dozen argument loops rather than of one function — exactly the
//! kind of copy that drifts. This test reads the verbs out of the index `mx
//! --help` prints (the surface's own output, not a second list) and asks each of
//! them for a flag that does not exist.

mod common;

use common::*;

/// The verb paths the overview index lists.
///
/// The synopsis is a column: everything before the first run of two spaces is
/// the invocation (`mx worker status NAME STATE`), and what follows is its
/// description, which can itself contain `|` (`running|waiting|done`). One
/// column can name several invocations (`mx | mx tui | mx dashboard`,
/// `mx objective list|show|write|rm`), so it is split on `|` and rebuilt with
/// the first part's head.
fn indexed_verbs(p: &Project) -> Vec<String> {
    let (ok, out, err) = p.run(&["--help"]);
    assert!(ok, "{err}");
    let mut verbs = Vec::new();
    for line in out.lines() {
        if !line.starts_with("  mx ") {
            continue;
        }
        // The synopsis column: up to the first two-space run.
        let column = match line[2..].find("  ") {
            Some(at) => &line[2..2 + at],
            None => &line[2..],
        };
        let mut head: Option<String> = None;
        for part in column.split('|') {
            let part = part.trim();
            let part = part.strip_prefix("mx ").unwrap_or(part).trim();
            // `(--before DATE | --worker NAME)` and `[--done|--failed]` split
            // into option fragments; those are flags of the verb, not verbs.
            if part.starts_with('-') || part.starts_with('(') {
                continue;
            }
            let words: Vec<&str> = part
                .split_whitespace()
                .take_while(|word| {
                    !word.is_empty()
                        && word
                            .chars()
                            .all(|c| c.is_ascii_lowercase() || c == '-' || c == '|')
                        && (*word != "mx")
                })
                .collect();
            match words.as_slice() {
                [] => {}
                [only] => match &head {
                    Some(head) => verbs.push(format!("{head} {only}")),
                    None => verbs.push((*only).to_string()),
                },
                [first, second, ..] => {
                    verbs.push(format!("{first} {second}"));
                    head = Some((*first).to_string());
                }
            }
        }
    }
    verbs
}

/// Every advertised verb refuses a flag that does not exist, before it does
/// anything: a silently ignored flag is an instruction the user believes was
/// followed.
#[test]
fn every_advertised_verb_refuses_an_unknown_flag() {
    let p = Project::new("surface-unknown");
    write_config(&p.dir);
    let mut verbs = indexed_verbs(&p);
    verbs.sort();
    verbs.dedup();
    assert!(verbs.len() >= 15, "the index parse found too few verbs: {verbs:?}");

    let mut accepted = Vec::new();
    for verb in &verbs {
        let mut argv: Vec<&str> = verb.split(' ').collect();
        argv.push("--not-a-flag-mx-knows");
        let (ok, out, err) = p.run(&argv);
        if ok {
            accepted.push(format!("mx {} accepted it: {out}", verb));
            continue;
        }
        let named = err.contains("not-a-flag-mx-knows");
        if !named {
            // A verb can refuse earlier for another reason (a missing name, no
            // tty); say so rather than pretending the flag was the problem.
            accepted.push(format!(
                "mx {} failed without naming the flag: {err}",
                verb
            ));
        }
    }
    assert!(
        accepted.is_empty(),
        "{} of {} verbs: \n{}",
        accepted.len(),
        verbs.len(),
        accepted.join("\n")
    );
}
