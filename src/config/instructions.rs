//! The project instructions block `mx install <harness>` writes, and the
//! capability text the help pages render.
//!
//! A worker is steered through the mx CLI alone, so this text describes the
//! verbs (`mx worker spawn|list|wait|inbox|submit-result`) and nothing else:
//! there is no tool list, no server and no allowlist to advertise. The system
//! brief ([`crate::config::brief()`]) is a pointer to `mx --help` on purpose: it
//! no longer repeats this text on every spawn, so the project context file is
//! where the rule lives. `mx init`'s orchestrator notes are prose of their own:
//! they are written once and never regenerated, so an install cannot keep them
//! in step with this file.
use std::ops::Range;
use std::path::{Path, PathBuf};

use crate::util::{atomic_write, display_safe, ensure_dir, project_state_dir};

/// Marker so re-installing updates our block instead of duplicating it.
const INSTRUCTIONS_BEGIN: &str = "<!-- mx:begin -->";
const INSTRUCTIONS_END: &str = "<!-- mx:end -->";

/// The decision rule the project block states.
pub(crate) fn capability_rule_lines() -> Vec<String> {
    vec![
        "- A subagent is your harness's own helper: the harness runs it for a task".to_string(),
        "  and hands you the result. Use one for exploration, search, mechanical".to_string(),
        "  edits and fan-out.".to_string(),
        "- A worker is an isolated tmux session with its own harness, context window and"
            .to_string(),
        "  terminal: it keeps running after your turn, mx tracks it and the user can".to_string(),
        "  watch or steer it in the dashboard, and `--harness` can run a different".to_string(),
        "  harness. Use one when the work must outlive this turn, when the user should".to_string(),
        "  watch or steer it, or when it needs its own context window.".to_string(),
    ]
}

/// Width the harness list wraps at. Wrapping the list here keeps it in the same
/// measure as the other bullets and, with the built-ins the registry ships
/// today, breaks after `or` as the hand-written line did.
const CLI_LINE_WIDTH: usize = 68;

/// Hard ceiling for every rendered line of the block, continuation lines
/// included. The bullets measure 69–77 columns today; the test pins the ceiling
/// so a longer verb or a reformatted sentence cannot widen the block silently.
#[cfg(test)]
const BLOCK_MAX_WIDTH: usize = 80;

/// `- HARNESS is <registry>; NAME is a short role name.`, wrapped at
/// [`CLI_LINE_WIDTH`] with a two-space continuation indent.
///
/// The names come from `crate::harness::builtin_names()` so that adding or
/// removing a built-in moves this line with it: a second hand-written list is
/// exactly what let the brief advertise a harness mx no longer ships.
fn harness_line() -> Vec<String> {
    let names = crate::harness::builtin_names();
    let names = match names.rsplit_once(", ") {
        Some((head, last)) => format!("{head} or {last}"),
        // A one-harness build has no comma to turn into `or`.
        None => names,
    };
    wrap_words(
        &format!("- HARNESS is {names}; NAME is a short role name."),
        CLI_LINE_WIDTH,
    )
}

/// Greedy word wrap: a continuation line is indented by two spaces. A single
/// word longer than `width` gets its own line rather than being cut.
fn wrap_words(sentence: &str, width: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut current = String::new();
    for word in sentence.split(' ').filter(|w| !w.is_empty()) {
        let fits = current.chars().count() + 1 + word.chars().count() <= width;
        if current.is_empty() {
            current.push_str(word);
        } else if fits {
            current.push(' ');
            current.push_str(word);
        } else {
            lines.push(current);
            current = format!("  {word}");
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }
    lines
}

/// How to run a worker from a shell. Every harness reads this block or the
/// brief, so the shell form is the only form it needs.
pub(crate) fn capability_cli_lines() -> Vec<String> {
    // The spellings come from the command table, so this text cannot name a
    // verb or a flag the parser does not accept.
    let example = |path: &str| crate::vocabulary::surface::verb(path).map_or_default(|v| v.example);
    let command = |path: &str| {
        crate::vocabulary::surface::verb(path).map_or_default(|v| format!("mx {}", v.path))
    };
    let mut lines = vec![
        "- Start one with:".to_string(),
        format!("    {}", example("worker spawn")),
    ];
    lines.extend(harness_line());
    lines.push(format!(
        "- Watch them with `{} --json` and block with `{}`;",
        command("worker list"),
        command("worker wait"),
    ));
    lines.push(format!(
        "  a worker finishes with `{} --summary ...` and you",
        command("worker submit-result"),
    ));
    lines.push(format!(
        "  read the line with `{} NAME`.",
        command("worker inbox")
    ));
    lines.push("- Run `mx worker wait` in a background job (a shell `&` or your".to_string());
    lines.push("  harness's background mode), so the main loop is not blocked;".to_string());
    lines.push("  wait returns as soon as one selected worker is finished.".to_string());
    lines.push("- When a worker finishes and you have its result, clean it up:".to_string());
    lines.push(
        "  `mx worker kill NAME --forget` (or `mx worker prune --done --forget`).".to_string(),
    );
    lines.push("- mx documents itself: `mx worker spawn --help` and".to_string());
    lines.push("  `mx worker --help` print the exact options, so read them before".to_string());
    lines.push("  working around a missing feature.".to_string());
    // The playbook is compiled into mx, so this pointer reaches every harness
    // through the brief and the project context file. A harness skill ID would
    // only work in OpenCode.
    // The docs ship inside the binary, so this pointer reaches a worker in a
    // project that has no checkout of mx and no network.
    lines.push("- The docs are compiled in: `mx docs` prints the agents guide,".to_string());
    lines.push("  `mx docs architecture` the module map, `mx docs sharp-edges` the".to_string());
    lines.push("  invariants. They answer in any project, before the config loads.".to_string());
    lines.push(
        "- Before spawning your first worker, run `mx orchestrator-skill` to read".to_string(),
    );
    lines.push(
        "  the supervision playbook (`mx orchestrator-skill --checklist` for the".to_string(),
    );
    lines.push("  full reference). It ships inside mx, so it works in any harness.".to_string());
    lines
}

/// The project file `mx install <harness>` writes its block into, as the
/// registry names it. One place, so `mx doctor` asks about the file `mx install`
/// would have written instead of guessing `AGENTS.md`.
pub(crate) fn instructions_file_for(harness: &str) -> &'static str {
    // The file name lives in each driver's `install`; this mirrors the one
    // built-in that does not use AGENTS.md, and a harness mx does not ship (a
    // custom one) gets the default file.
    if crate::harness::from_name(harness).is_claude() {
        "CLAUDE.md"
    } else {
        "AGENTS.md"
    }
}

/// Whether the project carries mx's block for that harness. Read-only: doctor
/// only reports it.
pub(crate) fn has_instructions_block(root: &Path, harness: &str) -> bool {
    let path = root.join(instructions_file_for(harness));
    std::fs::read_to_string(path).is_ok_and(|text| matches!(block_span(&text), Ok(Some(_))))
}

pub(crate) fn instructions_text() -> String {
    let mut out = String::new();
    out.push_str(INSTRUCTIONS_BEGIN);
    out.push('\n');
    out.push_str(&instructions_body());
    out.push_str(INSTRUCTIONS_END);
    out.push('\n');
    out
}

/// Instruction prose for the project context file, without the file markers.
/// It renders the canonical parts, so a worker told how to choose between a
/// worker and a subagent does not read two different answers: the system
/// prompt (the brief) and this file say the same thing.
pub(crate) fn instructions_body() -> String {
    let mut out = String::new();
    out.push_str("## mx workers\n\n");
    out.push_str(
        "This project uses `mx` to run workers: isolated tmux sessions, each with its own\n",
    );
    out.push_str("harness.\n\n");
    for line in capability_rule_lines() {
        out.push_str(&line);
        out.push('\n');
    }
    for line in capability_cli_lines() {
        out.push_str(&line);
        out.push('\n');
    }
    out.push_str("- Each worker records its parent, so the dashboard shows the tree.\n");
    out
}

/// Read a file the project owns, treating a missing file as empty but
/// propagating any other I/O or UTF-8 error. `unwrap_or_default()` would turn a
/// read failure into an empty file, which the caller then overwrites — total
/// loss of whatever the project had written there.
fn read_or_empty(path: &Path) -> Result<String, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(format!(
            "cannot read {}: {}",
            display_safe(&path.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )),
    }
}

/// Advisory lock serialising the project's instructions writes. Returned as the
/// held lock file: it releases on drop. It lives in the state directory, not
/// next to the file: a sidecar there would be left in the user's repository,
/// and removing it after use is not safe against a waiter that already opened
/// it.
fn lock_instructions(root: &Path) -> Result<std::fs::File, String> {
    let state = project_state_dir(root);
    let lock_path = state.join("instructions.lock");
    let failed = |action: &str, e: &std::io::Error| {
        format!(
            "cannot {action} {}: {}",
            display_safe(&lock_path.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    };
    ensure_dir(&state).map_err(|e| failed("open", &e))?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)
        .map_err(|e| failed("open", &e))?;
    crate::util::lock_file(&file).map_err(|e| failed("lock", &e))?;
    Ok(file)
}

/// Byte range of mx's block in `text`, both marker lines included, or `None`
/// when the file has no marker.
///
/// Only a whole line is a marker: prose that quotes one is the user's text.
/// Anything but one begin line followed by one end line is refused, because
/// guessing where the block stops means deleting what the user wrote.
fn block_span(text: &str) -> Result<Option<Range<usize>>, String> {
    let (mut begins, mut ends) = (Vec::new(), Vec::new());
    let mut offset = 0;
    for (index, line) in text.split_inclusive('\n').enumerate() {
        match line.trim_end() {
            INSTRUCTIONS_BEGIN => begins.push((index + 1, offset)),
            INSTRUCTIONS_END => ends.push((index + 1, offset + line.len())),
            _ => {}
        }
        offset += line.len();
    }
    match (begins.as_slice(), ends.as_slice()) {
        ([], []) => Ok(None),
        ([(_, start)], [(_, end)]) if start < end => Ok(Some(*start..*end)),
        _ => {
            let lines = |marks: &[(usize, usize)]| match marks {
                [] => "missing".to_string(),
                _ => marks
                    .iter()
                    .map(|(line, _)| format!("line {line}"))
                    .collect::<Vec<_>>()
                    .join(", "),
            };
            Err(format!(
                "its mx block is damaged: expected one `{INSTRUCTIONS_BEGIN}` line ({}) followed by one `{INSTRUCTIONS_END}` line ({}). Nothing was written: fix or remove the markers, then run the install again",
                lines(&begins),
                lines(&ends)
            ))
        }
    }
}

/// Write (or update in place) the `<!-- mx:begin -->` block of `file_name`
/// under `root`, keeping whatever the project wrote outside it. Returns the
/// file really written: a symlink (`CLAUDE.md` -> `AGENTS.md`) is followed, not
/// replaced by a copy.
pub(crate) fn write_instructions(root: &Path, file_name: &str) -> Result<PathBuf, String> {
    let mut path = root.join(file_name);
    if path.is_symlink() {
        path = path.canonicalize().map_err(|e| {
            format!(
                "cannot follow the symlink {}: {}",
                display_safe(&path.display().to_string(), false),
                display_safe(&e.to_string(), false)
            )
        })?;
    }
    // Hold the lock across the read-merge-write so two concurrent installs
    // cannot clobber each other's block.
    let _lock = lock_instructions(root)?;
    let existing = read_or_empty(&path)?;
    let block = instructions_text();
    let span = block_span(&existing)
        .map_err(|e| format!("{}: {e}", display_safe(&path.display().to_string(), false)))?;
    let body = if let Some(span) = span {
        // The block already ends with one newline; the remainder's leading
        // newlines are the old separator. Keeping them would add a blank line
        // on every run, so rebuild the separator from scratch.
        let rest = existing[span.end..].trim_start_matches(['\r', '\n']);
        let separator = if rest.is_empty() { "" } else { "\n" };
        format!("{}{}{}{}", &existing[..span.start], block, separator, rest)
    } else if existing.trim().is_empty() {
        block
    } else {
        format!("{}\n\n{}", existing.trim_end(), block)
    };
    atomic_write(&path, &body).map_err(|e| {
        format!(
            "cannot write {}: {}",
            display_safe(&path.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })?;
    Ok(path)
}

#[cfg(test)]
mod tests;
