//! The canonical capability text every surface renders: the tool inventory,
//! the decision rule, the project instructions block and the Codex one-line
//! note. The brief, the project context file, the Codex note and the OMP
//! extension all derive from these functions so they cannot contradict each
//! other.
use crate::util::{atomic_write, display_safe};
use std::path::{Path, PathBuf};

use super::common::{lock_config, read_or_empty};

/// Marker so re-installing updates our block instead of duplicating it.
const INSTRUCTIONS_BEGIN: &str = "<!-- mx:begin -->";
const INSTRUCTIONS_END: &str = "<!-- mx:end -->";

/// Tools advertised to every harness. `tools/list`, the Codex
/// `enabled_tools` blocks and the instructions all derive from this list.
pub(crate) const TOOL_NAMES: &[&str] = &[
    "spawn_worker",
    "spawn_team",
    "wait_workers",
    "list_workers",
    "list_models",
    "read_worker",
    "message_worker",
    "message_parent",
    "message_children",
    "message_objective",
    "set_worker_status",
];

/// One entry per tool in `TOOL_NAMES` order: the call shape and what it is for,
/// written the way a harness describes its own tools. The brief (the system
/// prompt), the project instructions file and the Codex note all render this
/// table, so a tool reads the same wherever an agent meets it.
///
/// `debug_assert`ed against `TOOL_NAMES` in the tests below: a new tool without
/// an entry would be advertised by `tools/list` and invisible in the prompt.
pub(crate) const TOOL_DOCS: &[(&str, &str)] = &[
    (
        "spawn_worker",
        "`spawn_worker(name, task, harness?, model?, mx_tools?, directory?, objective?)` — start one worker in its own tmux session. It keeps running after your turn, so use it for work that must outlive the turn, for a different harness (`--harness`), or for a context window of its own.",
    ),
    (
        "spawn_team",
        "`spawn_team(workers[], objective?, directory?, mx_tools?, harness?, max_in_flight?, memory_budget_mb?, stream_timeout_secs?)` — start a whole team from one spec: one call, one report naming which members started and which did not. Use it instead of calling `spawn_worker` in a loop when the work is a fan-out.",
    ),
    (
        "wait_workers",
        "`wait_workers(names?, objective?, parent?, idle_settle?, timeout_seconds?)` — block, server-side, until the workers finish. Use it instead of polling `list_workers` in a loop.",
    ),
    (
        "list_workers",
        "`list_workers(objective?, parent?, limit?, view?)` — list the workers with their status, harness, session and parent, as JSON.",
    ),
    (
        "list_models",
        "`list_models(harness?)` — the model names a harness offers, so a model pinned at spawn is one the harness actually has.",
    ),
    (
        "read_worker",
        "`read_worker(name, inbox?, since?, messages?, response_format?)` — a worker's current terminal output, or with `inbox:true` the result lines it reported (each line returned to a given reader at-least-once), or with `messages:true` what you sent it.",
    ),
    (
        "message_worker",
        "`message_worker(name, message)` — send a message into a running worker's session.",
    ),
    (
        "message_parent",
        "`message_parent(message)` — message the worker that spawned this session, without knowing its name.",
    ),
    (
        "message_children",
        "`message_children(message, depth?)` — message your direct children, or your whole subtree with `depth`.",
    ),
    (
        "message_objective",
        "`message_objective(objective?, parent?, message)` — one message to every live worker of a scope; the caller and its ancestors are never targets.",
    ),
    (
        "set_worker_status",
        "`set_worker_status(name, status)` — set a worker to running, waiting, done, error or paused.",
    ),
];

/// The one tool deliberately outside `TOOL_NAMES` and the tool policy: an agent
/// that hits a broken harness must always be able to report it, including a
/// worker started with `--mx-tools none`. `tools/list` and both harness
/// allowlists add it explicitly; `call_tool` serves it before the gate.
pub(crate) const FEEDBACK_TOOL: &str = "report_feedback";

/// Longest server-side wait accepted by `wait_workers`.
pub(crate) const WAIT_WORKERS_MAX_SEC: u64 = 120;
/// Codex's per-call timeout must outlive the longest `wait_workers` request.
pub(crate) const TOOL_TIMEOUT_SEC: u64 = 130;

/// Opening line of the canonical capability text.
pub(crate) const CAPABILITY_TITLE: &str =
    "mx workers (an extra capability, alongside your normal subagents):";

/// The rule itself, naming no tools and no CLI syntax: a surface where the
/// tools are already in hand (an MCP tool description) states the decision and
/// nothing else, and one that must respect a restricted tool policy can render
/// this part verbatim without advertising tools the worker cannot call.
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

/// Width the harness list wraps at. The other bullets in this block sit within
/// 69–74 columns; wrapping the list here keeps it in the same measure and, with
/// the built-ins the registry ships today, breaks after `or` as the hand-written
/// line did.
const CLI_LINE_WIDTH: usize = 68;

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

/// How to start a worker from a shell, for a reader that may not have the mx
/// tools wired at all.
pub(crate) fn capability_cli_lines() -> Vec<String> {
    // The spellings come from the command table, so this text cannot name a
    // verb or a flag the parser does not accept.
    let example = |path: &str| {
        crate::cli::surface::verb(path)
            .map(|v| v.example)
            .unwrap_or_default()
    };
    let command = |path: &str| {
        crate::cli::surface::verb(path)
            .map(|v| format!("mx {}", v.path))
            .unwrap_or_default()
    };
    let mut lines = vec![
        "- Start one with:".to_string(),
        format!("    {}", example("worker spawn")),
    ];
    lines.extend(harness_line());
    lines.push("- Add `--mx-tools parent-only` to let it answer you and nothing else.".to_string());
    lines.push(format!(
        "- Watch them with `{} --json` and block with `{}`;",
        command("worker list"),
        command("worker wait"),
    ));
    lines.push(format!(
        "  a worker finishes with `{} --summary ...`, and you read the line",
        command("worker submit-result"),
    ));
    lines.push(format!("  with `{} NAME`.", command("worker inbox")));
    lines
}

/// How to call the tools, and how to reach this text: only for surfaces whose
/// reader may actually see every tool name.
pub(crate) fn capability_tool_lines() -> Vec<String> {
    capability_tool_lines_for(&crate::policy::ToolPolicy::all())
}

/// The same section narrowed to `policy`.
///
/// A restricted worker must not read an inventory it cannot use: `tools/list`
/// serves only the allowed subset and every call to a hidden tool is refused, so
/// naming the full set is an invitation to burn its context on refusals. The
/// `wait_workers` advice is dropped for the same reason, and the Prime note only
/// applies to a reader that has the MCP tools at all.
pub(crate) fn capability_tool_lines_for(policy: &crate::policy::ToolPolicy) -> Vec<String> {
    let mut lines =
        vec!["- Tools available in this session, like the harness's own tools:".to_string()];
    for (name, doc) in TOOL_DOCS {
        if policy.allows(name) {
            lines.push(format!("  - {doc}"));
        }
    }
    lines.push(
        "  - `report_feedback(feedback, context?)` — report a problem, a missing capability or confusing behaviour to the human running mx; always available, even under a restricted tool policy."
            .to_string(),
    );
    lines.push("- mx documents itself: `mx worker spawn --help` and".to_string());
    lines.push("  `mx worker --help` print the exact options, so read them before".to_string());
    lines.push("  working around a missing feature.".to_string());
    // The playbook is compiled into mx, so this pointer reaches every harness
    // through the brief, the project context file and the Codex note. A harness
    // skill ID would only work in OpenCode.
    lines.push(
        "- Before spawning your first worker, run `mx orchestrator-skill` to read".to_string(),
    );
    lines.push(
        "  the supervision playbook (`mx orchestrator-skill --checklist` for the".to_string(),
    );
    lines.push("  full reference). It ships inside mx, so it works in any harness.".to_string());
    lines
}

/// The complete canonical text for `policy`. The shell form is dropped for a
/// worker the CLI gate refuses to let spawn: telling a `parent-only` worker to
/// run `mx worker spawn` is advice its next command rejects.
pub(crate) fn capability_lines_for(policy: &crate::policy::ToolPolicy) -> Vec<String> {
    let mut lines = vec![CAPABILITY_TITLE.to_string()];
    lines.extend(capability_rule_lines());
    if policy.allows("spawn_worker") {
        lines.extend(capability_cli_lines());
    }
    lines.extend(capability_tool_lines_for(policy));
    lines
}

/// Flatten bullet lines into one paragraph: a bullet loses its marker and a
/// wrapped line loses its indent, so a single-line surface (a tool description,
/// a TOML value) reads as prose instead of a mangled list.
fn paragraph_of(lines: &[String]) -> String {
    let mut out = String::new();
    for raw in lines {
        let text = raw.trim();
        let text = text.strip_prefix("- ").unwrap_or(text);
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(text);
    }
    out
}

/// Just the rule, as one paragraph. A surface that takes a single line (an MCP
/// tool description, a TOML value) still has to state the decision, because
/// that is the text a model reads while it is choosing.
pub(crate) fn capability_rule_paragraph() -> String {
    paragraph_of(&capability_rule_lines())
}

/// One-line reminder for a harness that takes a single string and has no
/// project context file of its own (Codex `developer_instructions`). The
/// canonical title is dropped because this text already opens with the same
/// information, and the value must stay on one line: `toml_string` does not
/// escape newlines. The shell form is left out: the harness reading this has
/// the tools themselves.
pub(crate) fn prompt_note() -> String {
    let mut lines = capability_rule_lines();
    lines.extend(capability_tool_lines());
    format!("You have the mx worker tools. {}", paragraph_of(&lines))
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

/// Ensure every advertised tool is named in the harness instructions.
#[cfg(test)]
pub(crate) fn tool_names_missing_from_instructions() -> Vec<&'static str> {
    let text = instructions_text();
    TOOL_NAMES
        .iter()
        .copied()
        .chain(std::iter::once(FEEDBACK_TOOL))
        .filter(|name| !text.contains(name))
        .collect()
}

/// Instruction prose for the project context file, without the file markers.
/// It renders the canonical parts so a worker told how to choose between a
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
    for line in capability_tool_lines() {
        out.push_str(&line);
        out.push('\n');
    }
    out.push_str("- Each worker records its parent, so the dashboard shows the tree.\n");
    out
}

pub(crate) fn enabled_tools_toml(policy: &crate::policy::ToolPolicy) -> String {
    // `navigate` is a policy name for CLI verbs, not an MCP tool: the harness
    // allowlist must stay the tools the server actually serves. The feedback
    // box is added unconditionally below.
    let mut names: Vec<String> = TOOL_NAMES
        .iter()
        .filter(|name| policy.allows(name))
        .map(|name| format!("\"{name}\""))
        .collect();
    names.push(format!("\"{FEEDBACK_TOOL}\""));
    format!("[{}]", names.join(","))
}

pub(crate) fn write_instructions(root: &Path, file_name: &str) -> Result<PathBuf, String> {
    let path = root.join(file_name);
    // Hold the per-file lock across the read-merge-write so two concurrent
    // installs/spawns cannot clobber each other's block.
    let _lock = lock_config(&path, false)?;
    let existing = read_or_empty(&path)?;
    let block = instructions_text();
    let body = if let (Some(start), Some(end)) = (
        existing.find(INSTRUCTIONS_BEGIN),
        existing.find(INSTRUCTIONS_END),
    ) {
        let end = end + INSTRUCTIONS_END.len();
        // The block already ends with one newline; the remainder's leading
        // newlines are the old separator. Keeping them would add a blank line
        // on every run, so rebuild the separator from scratch.
        let rest = existing[end..].trim_start_matches('\n');
        let separator = if rest.is_empty() { "" } else { "\n" };
        format!("{}{}{}{}", &existing[..start], block, separator, rest)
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
