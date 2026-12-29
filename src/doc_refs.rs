//! Dead cross-reference guard: a name a doc comment cites must exist.
//!
//! `forge doc` is off-limits here, so nothing checked doc comments and four
//! references to things that no longer exist (a `crate::tui::render` link, a
//! `push_data2`, two mentions of the removed preview clock) survived a whole
//! feature cycle. This module reads the sources and pins two rules over
//! [`ZONES`]:
//!
//! 1. **An intra-doc link resolves.** A `crate::`/`super::`/`self::` path is
//!    walked module by module against the real files and must end in an item,
//!    a glob or named re-export, or a member of a type; any other link's last
//!    segment must at least occur as an identifier in the crate's code.
//! 2. **A name cited in backticks exists.** Its last lowercase segment must
//!    occur as an identifier in the crate's code, unless it is an OS or
//!    third-party name listed in [`EXTERNAL`].
//!
//! Both rules are deliberately one-sided: a false alarm breaks the build, so
//! anything this scanner cannot prove is accepted. It never judges prose, and
//! it does not check that a name is used the way its comment claims — only
//! that it exists (see the note on `super::` re-exports in
//! `defines_in_module`).
#![cfg(test)]

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

/// The doc comments under guard: the dashboard's rendering and input paths.
const ZONES: [&str; 3] = ["src/tui", "src/term", "src/dashboard"];

/// Names the comments cite on purpose that are not crate items: C library
/// calls, kernel `termios` names and field names, a cargo profile, and the
/// file that describes them.
const EXTERNAL: [&str; 8] = [
    "libc",
    "fstat",
    "tcsetattr",
    "tcflag_t",
    "c_line",
    "c_cc",
    "termbits",
    "dist",
];

/// Item keywords whose next identifier names the item.
const DECL_KEYWORDS: [&str; 9] = [
    "fn", "struct", "enum", "trait", "type", "const", "static", "mod", "union",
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

/// The module path of a file, e.g. `src/tui/paint/rows.rs` -> `tui::paint::rows`
/// and `src/tui/mod.rs` -> `tui`. The crate root is the empty string.
fn module_of(path: &Path) -> String {
    let rel = path.strip_prefix(manifest()).unwrap_or(path);
    let rel = rel.to_string_lossy().replace('\\', "/");
    let rel = rel.strip_prefix("src/").unwrap_or(&rel).to_string();
    let rel = rel.strip_suffix(".rs").unwrap_or(&rel).to_string();
    let rel = rel.strip_suffix("/mod").unwrap_or(&rel).to_string();
    let rel = match rel.as_str() {
        "lib" | "main" => String::new(),
        _ => rel,
    };
    rel.replace('/', "::")
}

/// The file holding a module, if the crate has one.
fn module_file(module: &str) -> Option<PathBuf> {
    if module.is_empty() {
        let main = manifest().join("src/main.rs");
        return main.is_file().then_some(main);
    }
    let rel = module.replace("::", "/");
    for candidate in [format!("src/{rel}.rs"), format!("src/{rel}/mod.rs")] {
        let path = manifest().join(candidate);
        if path.is_file() {
            return Some(path);
        }
    }
    None
}

/// Walk a `use` path against a base module: `crate`, `super` and `self` are
/// honoured, everything else descends.
fn resolve_path(base: &str, path: &str) -> String {
    let mut cur: Vec<String> = if base.is_empty() {
        Vec::new()
    } else {
        base.split("::").map(str::to_string).collect()
    };
    for seg in path.split("::") {
        match seg {
            "" | "self" => {}
            "crate" => cur.clear(),
            "super" => {
                cur.pop();
            }
            other => cur.push(other.to_string()),
        }
    }
    cur.join("::")
}

fn join_module(module: &str, seg: &str) -> String {
    if module.is_empty() {
        seg.to_string()
    } else {
        format!("{module}::{seg}")
    }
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

/// Whether this file declares an item called `name` (any visibility).
fn declares(text: &str, name: &str) -> bool {
    text.lines().filter(|l| !is_comment(l)).any(|line| {
        let ids = ident_tokens(line);
        ids.windows(2)
            .any(|w| DECL_KEYWORDS.contains(&w[0]) && w[1] == name)
            || ids
                .windows(3)
                .any(|w| w[0] == "macro_rules" && w[1] == "!" && w[2] == name)
    })
}

/// What a file's `use` clauses make visible in its module.
struct Uses {
    /// Sources of `use path::*`, resolved against the module.
    globs: Vec<String>,
    /// Every identifier any `use` clause mentions (loose on purpose).
    names: HashSet<String>,
}

fn uses(text: &str) -> Uses {
    const PREFIXES: [&str; 4] = ["use ", "pub use ", "pub(crate) use ", "pub(super) use "];
    let mut out = Uses {
        globs: Vec::new(),
        names: HashSet::new(),
    };
    for line in text.lines().filter(|l| !is_comment(l)) {
        let trimmed = line.trim();
        let Some(clause) = PREFIXES
            .iter()
            .find_map(|p| trimmed.strip_prefix(p))
            .map(|c| c.split(';').next().unwrap_or(c))
        else {
            continue;
        };
        if let Some(source) = clause.trim_end().strip_suffix("::*") {
            out.globs.push(source.trim().to_string());
        }
        out.names
            .extend(ident_tokens(clause).into_iter().map(str::to_string));
    }
    out
}

/// Whether `name` is reachable in `module`: declared there, named by one of its
/// `use` clauses, or reached through a `use path::*` re-export.
fn defines_in_module(module: &str, name: &str, depth: u32) -> bool {
    let Some(path) = module_file(module) else {
        return false;
    };
    let text = read(&path);
    if declares(&text, name) {
        return true;
    }
    let uses = uses(&text);
    if uses.names.contains(name) {
        return true;
    }
    depth > 0
        && uses
            .globs
            .iter()
            .any(|source| defines_in_module(&resolve_path(module, source), name, depth - 1))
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

/// Whether an intra-doc link `target`, written in `module`'s docs, resolves.
fn resolves(module: &str, target: &str, known: &HashSet<String>) -> bool {
    let target = target.strip_suffix("()").unwrap_or(target);
    let segs: Vec<&str> = target.split("::").collect();
    let Some((last, qualifiers)) = segs.split_last() else {
        return false;
    };
    let mut cur = module.to_string();
    for seg in qualifiers {
        match *seg {
            "crate" => {
                cur.clear();
                continue;
            }
            "super" => {
                cur = cur
                    .rsplit_once("::")
                    .map_or(String::new(), |(head, _)| head.to_string());
                continue;
            }
            "self" => continue,
            _ => {}
        }
        let candidate = join_module(&cur, seg);
        if module_file(&candidate).is_some() {
            cur = candidate;
        } else {
            // A segment that is not a module is taken for a type: the member is
            // then accepted if the crate uses that name anywhere.
            return known.contains(*last);
        }
    }
    defines_in_module(&cur, last, 3)
}

/// Whether `text` reads as one path-shaped link target, e.g. `crate::tui::paint`
/// or `ActionJobs::poll()`. Anything with spaces, generics or prose is not a
/// link this guard can judge.
fn is_link_target(text: &str) -> bool {
    let body = text.strip_suffix("()").unwrap_or(text);
    !body.is_empty()
        && body.split("::").all(|seg| {
            let mut chars = seg.chars();
            chars
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
                && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
        })
}

/// The link targets on one comment line.
fn links_in(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = line;
    while let Some(open) = rest.find('[') {
        let after_open = &rest[open + 1..];
        let Some(close) = after_open.find(']') else {
            break;
        };
        let inner = after_open[..close].trim().trim_matches('`').trim();
        if is_link_target(inner) {
            out.push(inner.to_string());
        }
        rest = &after_open[close + 1..];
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
fn every_qualified_doc_link_resolves() {
    let known = crate_identifiers();
    let mut found = Vec::new();
    for path in zone_files() {
        let module = module_of(&path);
        let name = path
            .strip_prefix(manifest())
            .unwrap_or(&path)
            .to_string_lossy()
            .into_owned();
        for (index, line) in read(&path).lines().enumerate() {
            if !is_comment(line) {
                continue;
            }
            for target in links_in(line) {
                if !resolves(&module, &target, &known) {
                    found.push(format!("{}:{}: `{target}`", name, index + 1));
                }
            }
        }
    }
    assert!(
        found.is_empty(),
        "doc links that do not resolve (rename or drop them, do not re-point them silently):\n{}",
        found.join("\n")
    );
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
