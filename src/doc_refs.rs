//! Guards over the crate's own sources, which no compiler pass checks.
//!
//! 1. **A name cited in backticks exists.** Four comments naming things that no
//!    longer exist (a `push_data2`, two mentions of the removed preview clock)
//!    survived a whole feature cycle. In the comments of [`ZONES`], the last
//!    lowercase segment of a cited name must occur as an identifier in the
//!    crate's code, unless it is an OS or third-party name listed in
//!    [`EXTERNAL`]. A false alarm breaks the build, so anything this scanner
//!    cannot prove is accepted: it never judges prose, nor whether a name is
//!    used the way its comment claims. Links are not its business: `cargo doc`
//!    resolves them (`rustdoc::broken_intra_doc_links` in `Cargo.toml`).
//! 2. **The module graph has no cycle.** `docs/architecture.md` says so.
#![cfg(test)]

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

/// The doc comments under guard: the dashboard's rendering and input paths.
const ZONES: [&str; 3] = ["src/tui", "src/term", "src/dashboard"];

/// Names the comments cite on purpose that are not crate items: C library
/// calls, kernel `termios` names and field names, a cargo profile, and the
/// file that describes them.
const EXTERNAL: [&str; 9] = [
    "libc",
    "sigset_t",
    "fstat",
    "tcsetattr",
    "tcflag_t",
    "c_line",
    "c_cc",
    "termbits",
    "dist",
];

fn manifest() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// Every `.rs` file below `dir`, in a stable order.
fn rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        if path.is_dir() {
            rs_files(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

fn crate_files() -> Vec<PathBuf> {
    let mut out = Vec::new();
    rs_files(&manifest().join("src"), &mut out);
    out
}

fn zone_files() -> Vec<PathBuf> {
    let mut out = Vec::new();
    for zone in ZONES {
        rs_files(&manifest().join(zone), &mut out);
    }
    out
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()))
}

/// A line that is part of a comment (doc or plain), and so citation text.
fn is_comment(line: &str) -> bool {
    line.trim_start().starts_with("//")
}

/// The identifiers of one line, in order.
fn ident_tokens(line: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = None;
    for (i, ch) in line.char_indices() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            start.get_or_insert(i);
        } else if let Some(begin) = start.take() {
            out.push(&line[begin..i]);
        }
    }
    if let Some(begin) = start {
        out.push(&line[begin..]);
    }
    out
}

/// Every identifier that occurs in the crate's *code* (comments excluded), so a
/// name only ever written in a comment is not found here.
fn crate_identifiers() -> HashSet<String> {
    let mut out = HashSet::new();
    for path in crate_files() {
        for line in read(&path).lines().filter(|l| !is_comment(l)) {
            out.extend(ident_tokens(line).into_iter().map(str::to_string));
        }
    }
    out
}

/// The spans one comment line marks as code, e.g. `` `push_data` ``.
fn backticked(line: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut spans = line.split('`');
    spans.next();
    while let Some(span) = spans.next() {
        out.push(span);
        spans.next();
    }
    out
}

/// The last lowercase segment of a cited token, when it looks like a crate
/// item rather than a key, a path or a type.
fn cited_name(token: &str) -> Option<String> {
    let token = token.trim();
    if token.is_empty() || token.contains(' ') {
        return None;
    }
    let body = token.strip_suffix("()").unwrap_or(token);
    let last = body.rsplit([':', '.']).next().unwrap_or(body).trim();
    let looks_like_item = last.len() >= 4
        && last.starts_with(|c: char| c.is_ascii_lowercase() || c == '_')
        && last
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
    if !looks_like_item {
        return None;
    }
    Some(last.to_string())
}

#[test]
fn every_name_cited_in_backticks_exists() {
    let known = crate_identifiers();
    let mut found = Vec::new();
    for path in zone_files() {
        let name = path
            .strip_prefix(manifest())
            .unwrap_or(&path)
            .to_string_lossy()
            .into_owned();
        for (index, line) in read(&path).lines().enumerate() {
            if !is_comment(line) {
                continue;
            }
            for span in backticked(line) {
                let Some(cited) = cited_name(span) else {
                    continue;
                };
                if known.contains(&cited) || EXTERNAL.contains(&cited.as_str()) {
                    continue;
                }
                found.push(format!("{name}:{}: `{cited}`", index + 1));
            }
        }
    }
    assert!(
        found.is_empty(),
        "names cited in comments that exist nowhere in the code \
         (add the real name, or EXTERNAL if it is not a crate item):\n{}",
        found.join("\n")
    );
}

/// A file that only a test build compiles.
fn is_test_file(rel: &Path, text: &str) -> bool {
    text.contains("#![cfg(test)]")
        || rel.iter().any(|part| {
            let part = part.to_string_lossy();
            part.starts_with("test") || part.ends_with("_tests.rs")
        })
}

/// `text` without its comments and its `#[cfg(test)]` items, line for line.
/// rustfmt ends an item in the column of its attribute.
fn production_code(text: &str) -> String {
    let indent = |line: &str| line.len() - line.trim_start().len();
    let mut out = String::new();
    let mut skipping: Option<usize> = None;
    for line in text.lines() {
        if let Some(column) = skipping {
            if indent(line) == column && !is_comment(line) && line.ends_with([';', '}', ',']) {
                skipping = None;
            }
        } else if line.trim() == "#[cfg(test)]" {
            skipping = Some(indent(line));
        } else if !is_comment(line) {
            out.push_str(line);
        }
        out.push('\n');
    }
    out
}

/// The modules that `code`, the text after one `crate::`, names: one path, or
/// the heads of a `{a, b::c}` group.
fn named_modules(code: &str) -> Vec<&str> {
    let head = |path: &'_ str| {
        path.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or(path.len())
    };
    let Some(group) = code.strip_prefix('{') else {
        return vec![&code[..head(code)]];
    };
    let mut out = Vec::new();
    let mut depth = 0;
    let mut start = 0;
    for (at, c) in group.char_indices() {
        match c {
            '{' => depth += 1,
            ',' | '}' if depth == 0 => {
                let path = group[start..at].trim();
                out.push(&path[..head(path)]);
                start = at + 1;
                if c == '}' {
                    break;
                }
            }
            '}' => depth -= 1,
            _ => {}
        }
    }
    out
}

/// Top-level module -> the top-level modules its production code names, each
/// with the first place that does.
fn module_graph() -> BTreeMap<String, BTreeMap<String, String>> {
    let src = manifest().join("src");
    let files: Vec<(PathBuf, String)> = crate_files()
        .into_iter()
        .map(|path| (path.strip_prefix(&src).unwrap().to_path_buf(), read(&path)))
        .collect();
    let module = |rel: &Path| {
        let first = Path::new(rel.iter().next().unwrap()).with_extension("");
        first.to_string_lossy().into_owned()
    };
    let modules: BTreeSet<String> = files.iter().map(|(rel, _)| module(rel)).collect();
    let mut graph: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    for (rel, text) in files.iter().filter(|(rel, text)| !is_test_file(rel, text)) {
        let own = module(rel);
        let code = production_code(text);
        let uses = graph.entry(own.clone()).or_default();
        for (at, found) in code.match_indices("crate::") {
            for used in named_modules(&code[at + found.len()..]) {
                if used != own && modules.contains(used) {
                    let line = code[..at].matches('\n').count() + 1;
                    uses.entry(used.to_string())
                        .or_insert_with(|| format!("src/{}:{line}", rel.display()));
                }
            }
        }
    }
    graph
}

#[test]
fn the_module_graph_has_no_cycle() {
    let mut graph = module_graph();
    assert!(
        graph["worker"].contains_key("registry") && graph["cli"].contains_key("util"),
        "the scan misses edges that exist: {graph:?}"
    );
    // Take away, one by one, the modules that use nothing that is left and
    // those that nothing left uses: only the circles stay.
    while let Some(outside) = graph
        .iter()
        .find(|(module, uses)| {
            !uses.keys().any(|used| graph.contains_key(used))
                || !graph.values().any(|uses| uses.contains_key(*module))
        })
        .map(|(module, _)| module.clone())
    {
        graph.remove(&outside);
    }
    let left: Vec<String> = graph
        .iter()
        .flat_map(|(module, uses)| {
            uses.iter()
                .filter(|(used, _)| graph.contains_key(*used))
                .map(move |(used, at)| format!("{module} -> {used}: {at}"))
        })
        .collect();
    assert!(
        left.is_empty(),
        "these modules use each other in a circle:\n{}",
        left.join("\n")
    );
}
