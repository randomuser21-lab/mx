//! `mx docs`: the project documentation, compiled into the binary.
//!
//! A worker launched by mx sees only mx. The docs used to be a tree in whichever
//! checkout the binary was built from, so an agent in another project had no
//! path to them; these tests pin that the text answers from a bare directory,
//! that every advertised topic exists, and that a wrong topic is refused with
//! the list rather than an empty page. The last test holds the pages to the
//! program: every command they quote gets through mx's own parser.

mod common;

use common::*;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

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

/// Every page a reader or an agent is given. `docs/archive` and `docs/audits`
/// quote the commands of their day.
fn pages() -> Vec<PathBuf> {
    fn collect(dir: &Path, deep: bool, out: &mut Vec<PathBuf>) {
        for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                if deep && !path.ends_with("docs/archive") && !path.ends_with("docs/audits") {
                    collect(&path, deep, out);
                }
            } else if path.extension().is_some_and(|ext| ext == "md") {
                out.push(path);
            }
        }
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut out = Vec::new();
    collect(root, false, &mut out);
    collect(&root.join("docs"), true, &mut out);
    collect(&root.join(".opencode"), true, &mut out);
    out.sort();
    out
}

/// The commands on one line of a code block: `$ `, a path to the binary and
/// variable assignments in front are dropped, and so is what a synopsis says
/// about the command after two spaces.
fn commands_on(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    for part in line.split(" && ").flat_map(|part| part.split("; ")) {
        let mut part = part.trim_start();
        part = part.strip_prefix("$ ").unwrap_or(part);
        while let Some((word, rest)) = part.split_once(' ') {
            if !word.contains('=') || word.starts_with('-') {
                break;
            }
            part = rest;
        }
        let (word, rest) = part.split_once(' ').unwrap_or((part, ""));
        if word == "mx" || word.ends_with("/mx") {
            let end = rest
                .match_indices("  ")
                .map(|(at, _)| at)
                .find(|at| !rest[*at..].trim_start().starts_with(['[', '(', '-', '|']))
                .unwrap_or(rest.len());
            out.push(format!("mx {}", &rest[..end]));
        }
    }
    out
}

/// Every command a page quotes, with its line: the code spans that start with
/// `mx `, and the lines of code blocks that run mx.
fn quoted_commands(text: &str) -> Vec<(usize, String)> {
    let mut out: Vec<(usize, String)> = Vec::new();
    let mut fenced = false;
    // The paragraph being read, and the line it starts on. A span may cross
    // lines but not paragraphs, so an odd backtick spoils only its own.
    let mut prose = (1, String::new());
    // Whether the previous line of a code block was a command still open.
    let mut open = false;
    for (at, line) in text.lines().chain([""]).enumerate() {
        let number = at + 1;
        let fence = line.trim_start().starts_with("```");
        let indented = !fenced
            && line.starts_with("    ")
            && (prose.1.is_empty() || prose.1.trim_end().ends_with(':'));
        if fenced && !fence || indented {
            let more = line.trim_start();
            let goes_on = line.starts_with(' ') && more.starts_with(['[', '(', '-']);
            match out.last_mut() {
                Some((_, last)) if open && (last.ends_with('\\') || goes_on) => {
                    let whole = format!("{} {more}", last.trim_end_matches('\\'));
                    *last = whole;
                }
                _ => {
                    let found = commands_on(line);
                    open = !found.is_empty();
                    out.extend(found.into_iter().map(|command| (number, command)));
                }
            }
            continue;
        }
        open = false;
        if !fence && !line.trim().is_empty() {
            if prose.1.is_empty() {
                prose.0 = number;
            }
            prose.1.push_str(line);
            prose.1.push('\n');
            continue;
        }
        fenced ^= fence;
        let (first, paragraph) = std::mem::take(&mut prose);
        let mut before = 0;
        for (index, span) in paragraph.split('`').enumerate() {
            if index % 2 == 1 && span.starts_with("mx ") {
                let line = first + paragraph[..before].matches('\n').count();
                // A table escapes its pipes, and a list of choices may be
                // wrapped after one.
                let words: Vec<&str> = span.split_whitespace().collect();
                let span = words.join(" ").replace("\\|", "|");
                out.push((line, rejoin_choices(&span)));
            }
            before += span.len() + 1;
        }
    }
    out
}

/// `a|b| c` as `a|b|c`, but `a | b` as it is.
fn rejoin_choices(span: &str) -> String {
    let mut out = String::new();
    for word in span.split(' ') {
        let wrapped = out.ends_with('|') && !out.ends_with(" |");
        if !out.is_empty() && !wrapped {
            out.push(' ');
        }
        out.push_str(word);
    }
    out
}

/// One word of a quoted command: its text, the number of the bracket pair it is
/// in (0 outside), and whether it was in quotes.
type Word = (String, usize, bool);

/// The words of a quoted command, up to a comment, a pipe or a redirection.
fn words(command: &str) -> Vec<Word> {
    let mut out: Vec<Word> = Vec::new();
    let mut group = Vec::new();
    let mut groups = 0;
    let mut chars = command.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            ' ' => {}
            '[' | '(' => {
                groups += 1;
                group.push(groups);
            }
            ']' | ')' => {
                group.pop();
            }
            '"' | '\'' => {
                let text = chars.by_ref().take_while(|next| *next != c).collect();
                out.push((text, group.last().copied().unwrap_or(0), true));
            }
            _ => {
                let mut word = String::from(c);
                let mut angle = c == '<';
                while let Some(next) =
                    chars.next_if(|next| angle || !matches!(next, ' ' | '[' | ']' | '(' | ')'))
                {
                    angle = next == '<' || angle && next != '>';
                    word.push(next);
                }
                let outside = group.is_empty();
                if outside && (matches!(&*word, "|" | "||" | "&" | ">" | "<") || word == "2>&1") {
                    break;
                }
                if word.starts_with('#') {
                    break;
                }
                // `NAME...` is a name; alone, the dots are the value of the option
                // before them, or nothing.
                let dots = matches!(&*word, "..." | "…");
                let word = word.trim_end_matches("...").trim_end_matches('…');
                if dots && out.last().is_some_and(|(last, ..)| last.starts_with('-')) {
                    out.push(("TEXT".to_string(), 0, false));
                } else if !word.is_empty() && word != "|" {
                    out.push((word.to_string(), group.last().copied().unwrap_or(0), false));
                }
            }
        }
    }
    out
}

/// What a page writes in capitals, in `<angles>`, in `{braces}` or as `$NAME`
/// stands for a value; anything else is typed as it is.
fn filled(word: &str) -> String {
    if word.starts_with(['/', '~']) || word.starts_with("../") {
        // A directory of the reader's machine.
        return ".".to_string();
    }
    let name = word.trim_matches(['<', '>']);
    // `SPEC.json` is one too.
    let stem = name.split('.').next().unwrap_or(name);
    let capitals = stem.contains(|c: char| c.is_ascii_uppercase())
        && !stem.contains(|c: char| c.is_ascii_lowercase());
    if word.starts_with('-') || !(capitals || word.starts_with(['<', '{', '$'])) {
        return word.to_string();
    }
    match name.to_ascii_lowercase().as_str() {
        "harness" => "claude",
        "state" => "done",
        "cursor" => "eyJvZmZzZXQiOjAsImxpbmUiOjB9",
        "date" => "2026-01-01",
        "dir" | "path" => ".",
        "topic" => "agents",
        "command" | "cmd" => "doctor",
        "verb" | "subcommand" => "list",
        // A name, a number and a text at once.
        _ => "1",
    }
    .to_string()
}

/// The argument lists a quoted command stands for. A synopsis is taken with all
/// its options. `--name|-n NAME` is both spellings, each with the value; any
/// other `a|b` is one command for each choice.
fn argvs(command: &str) -> Vec<Vec<String>> {
    let mut words = words(command.strip_prefix("mx ").unwrap_or_default());
    // `mx list/open/kill` names three commands.
    if let Some((verb, ..)) = words.first_mut() {
        if verb.chars().all(|c| c.is_ascii_lowercase() || c == '/') {
            *verb = verb.replace('/', "|");
        }
    }
    let mut out: Vec<Vec<String>> = vec![Vec::new()];
    // `--` only says that a text follows.
    words.retain(|(word, _, quoted)| *quoted || word != "--");
    let mut i = 0;
    while let Some((word, group, quoted)) = words.get(i) {
        i += 1;
        if *quoted || !word.contains('|') {
            let word = if *quoted { word.clone() } else { filled(word) };
            for argv in &mut out {
                argv.push(word.clone());
            }
        } else if word.starts_with('-') {
            let value = words
                .get(i)
                .filter(|(next, at, _)| at == group && !next.starts_with('-'))
                .map(|(next, ..)| filled(next.split('|').next().unwrap_or(next)));
            i += usize::from(value.is_some());
            for argv in &mut out {
                for option in word.split('|') {
                    argv.push(option.to_string());
                    argv.extend(value.clone());
                }
            }
        } else {
            out = word
                .split('|')
                .flat_map(|choice| {
                    out.iter().cloned().map(move |mut argv| {
                        argv.push(filled(choice));
                        argv
                    })
                })
                .collect();
        }
    }
    out
}

/// What the pages quote to say that mx does not have it.
const ABSENT: &[&str] = &[
    "mx message",
    "mx send",
    "mx worker log",
    "mx worker purge",
    "mx worker rm --purge",
];

/// An option no command has. Every command reads its arguments in order and
/// refuses the first one it does not know, before it does anything: when the
/// refusal names this one, everything in front of it was accepted.
const END: &str = "--end-of-quoted-command";

/// Give one argument list to mx: `Err` with mx's own words when it is refused.
fn parse(p: &Project, argv: &[String]) -> Result<(), String> {
    let run = |argv: &[&str]| {
        let (ok, _, err) = p.run(argv);
        let first = err.lines().next().unwrap_or_default();
        (ok, first.trim_start_matches("mx: ").to_string())
    };
    let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
    let page = ["help", "docs", "doc", "--docs", "--help", "--version", "-V"];
    if argv.first().is_some_and(|first| page.contains(first))
        || argv.iter().any(|word| matches!(*word, "--help" | "-h"))
    {
        let (ok, err) = run(&argv);
        return if ok { Ok(()) } else { Err(err) };
    }
    let verb = argv[..argv.len().min(2)].join(" ");
    // After the first word of a text everything is text, so there the unknown
    // option goes in front of the words that follow the last option.
    let text = ["worker send", "worker broadcast", "objective write"].contains(&&*verb);
    let mut at = argv.len();
    while text && at > 2 && !argv[at - 1].starts_with('-') {
        at -= 1;
    }
    if verb == "worker broadcast" && at > 2 {
        // Its options all take a value.
        at = (at + 1).min(argv.len());
    }
    let mut probe = argv.clone();
    probe.insert(at, END);
    let (ok, err) = run(&probe);
    if ok || !err.contains(END) {
        return Err(err);
    }
    // `prune` also judges its options together, and finds nothing to do here.
    if verb == "worker prune" && argv.len() > 2 {
        let (ok, err) = run(&argv);
        return if ok { Ok(()) } else { Err(err) };
    }
    Ok(())
}

/// Agents type what the pages say, so a page that quotes an option mx does not
/// have, or a combination it refuses, is a bug like one in the code.
#[test]
fn every_quoted_command_gets_through_the_parser() {
    let p = Project::new("docs-commands");
    write_config(&p.dir);
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut parsed: BTreeMap<Vec<String>, Result<(), String>> = BTreeMap::new();
    let mut refused = Vec::new();
    for page in pages() {
        let name = page.strip_prefix(root).unwrap().display().to_string();
        for (line, command) in quoted_commands(&fs::read_to_string(&page).unwrap()) {
            for argv in argvs(&command) {
                let result = parsed
                    .entry(argv)
                    .or_insert_with_key(|argv| parse(&p, argv));
                match result {
                    Err(err) if !ABSENT.contains(&&*command) => {
                        refused.push(format!("{name}:{line}: `{command}`: {err}"));
                    }
                    Ok(()) if ABSENT.contains(&&*command) => {
                        refused.push(format!("{name}:{line}: `{command}` exists now"));
                    }
                    _ => {}
                }
            }
        }
    }
    assert!(
        parsed.len() > 40,
        "only {} commands found: the pages are not read",
        parsed.len()
    );
    assert!(
        refused.is_empty(),
        "{} quoted commands are refused:\n{}",
        refused.len(),
        refused.join("\n")
    );
}
