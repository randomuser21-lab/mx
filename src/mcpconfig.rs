//! Per-session MCP wiring. Each harness gets the mx server natively, without
//! requiring writes to the user's global config directories.
use crate::config::Config;
use crate::registry::{self, Json};
use crate::util::{atomic_write, display_safe};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

pub fn mx_binary() -> PathBuf {
    std::env::current_exe().unwrap_or_else(|_| PathBuf::from("mx"))
}

/// Read a user-owned config file, treating a missing file as empty but
/// propagating any other I/O or UTF-8 error. The old `unwrap_or_default()`
/// silently turned a read failure into an empty file, which the caller then
/// overwrote with a minimal doc — total loss of the user's other servers and
/// keys. A missing file is the only case that means "start fresh".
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

/// Advisory lock guarding one config file's read-merge-write. Returned as the
/// held lock file: it releases on drop. A project file uses a sidecar
/// `<path>.lock`; a user-level file uses a global `state_home()/locks/<hash>.lock`
/// so two spawns in *different* projects still serialise on the one file they
/// share (a per-project `registry::lock` would not). The lock is a separate
/// inode from the config, so the atomic rename that writes the config never
/// swaps the locked file out from under a waiter.
fn lock_config(path: &Path, user_level: bool) -> Result<std::fs::File, String> {
    let lock_path = if user_level {
        let hash = crate::util::fnv1a(&path.display().to_string());
        crate::util::state_home()
            .join("locks")
            .join(format!("mcpconfig-{:016x}.lock", hash))
    } else {
        let mut name = path.as_os_str().to_os_string();
        name.push(".lock");
        PathBuf::from(name)
    };
    if let Some(dir) = lock_path.parent() {
        crate::util::ensure_dir(dir).map_err(|e| {
            format!(
                "cannot create {}: {}",
                display_safe(&dir.display().to_string(), false),
                display_safe(&e.to_string(), false)
            )
        })?;
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)
        .map_err(|e| {
            format!(
                "cannot open {}: {}",
                display_safe(&lock_path.display().to_string(), false),
                display_safe(&e.to_string(), false)
            )
        })?;
    registry::lock_file(&file).map_err(|e| {
        format!(
            "cannot lock {}: {}",
            display_safe(&lock_path.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })?;
    Ok(file)
}

/// The declaration `omp_extension_body` rewrites. A file still carrying it was
/// written before the rule existed (or by a template copy) and must not be
/// treated as current: the fingerprint covers the template *and* the rule, so a
/// body that kept the sentinel would advertise the fallback description while
/// looking up to date.
const OMP_RULE_DECLARATION: &str = "= \"__MX_CAPABILITY_RULE__\";";

/// Escape a value for the inside of a JavaScript double-quoted string.
fn js_string_literal(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

/// The extension text with the canonical rule injected and the binary path left
/// as its sentinel. This is what the repository commits: it carries the rule a
/// model reads while deciding, and it survives a spawn without mx rewriting the
/// tracked file with a machine-specific path.
fn omp_extension_rule_body() -> &'static str {
    // The 24 KB template with the canonical rule injected never changes for the
    // life of the process, so build it once and hand out a borrow: callers no
    // longer re-include and re-copy the template on every spawn.
    static BODY: OnceLock<String> = OnceLock::new();
    BODY.get_or_init(|| {
        include_str!("../tools/mx-omp.ts").replacen(
            "__MX_CAPABILITY_RULE__",
            &js_string_literal(&crate::mcpconfig::capability_rule_paragraph()),
            1,
        )
    })
    .as_str()
}

/// The OMP extension text with the binary path and the canonical capability
/// rule baked in. `replacen(1)`: only the declaration gets the value; the
/// guard inside the next line must keep its sentinel, otherwise the comparison
/// always matches and the fallback never fires.
fn omp_extension_body(mx: &str) -> String {
    // Assemble the fingerprint, the cached rule body and the binary path into a
    // single buffer: one allocation instead of a `replacen` copy of the 24 KB
    // body plus a `format!` copy. Only the first `__MX_BIN__` is substituted,
    // matching `replacen(_, _, 1)`.
    let body = omp_extension_rule_body();
    let bin = js_string_literal(mx);
    let fp = extension_fingerprint();
    let mut out = String::with_capacity(fp.len() + 1 + body.len() + bin.len());
    out.push_str(&fp);
    out.push('\n');
    match body.find("__MX_BIN__") {
        Some(pos) => {
            out.push_str(&body[..pos]);
            out.push_str(&bin);
            out.push_str(&body[pos + "__MX_BIN__".len()..]);
        }
        None => out.push_str(body),
    }
    out
}

/// The extension text for a copy the repository tracks: the fingerprint and the
/// canonical rule, with the binary path left as its sentinel so a spawn never
/// bakes a machine-specific absolute path into a tracked file. The template
/// resolves the sentinel to `mx` on PATH.
fn omp_extension_tracked_body() -> String {
    format!("{}\n{}", extension_fingerprint(), omp_extension_rule_body())
}

/// Marker identifying the extension text this binary would write. A copy
/// without it comes from an older mx and is refreshed before use, so an
/// upgraded binary never keeps advertising a stale tool schema. The hash
/// covers the template and the injected capability rule — the two things that
/// change the text — and nothing else, so the marker does not depend on where
/// the binary happens to live.
fn extension_fingerprint() -> String {
    // The hash covers the template and the injected rule, both fixed for the
    // process, so compute it once instead of re-including the 24 KB template
    // and re-hashing it on every call.
    static FINGERPRINT: OnceLock<String> = OnceLock::new();
    FINGERPRINT
        .get_or_init(|| {
            let seeded = format!(
                "{}\u{0}{}",
                include_str!("../tools/mx-omp.ts"),
                crate::mcpconfig::capability_rule_paragraph()
            );
            format!("// mx-extension-schema: {:016x}", crate::util::fnv1a(&seeded))
        })
        .clone()
}

/// True when the installed copy is the text this binary would write. A file
/// that kept `OMP_RULE_DECLARATION` is rejected even if its header matches:
/// the header alone does not prove the rule was injected, and a copy without it
/// silences the `spawn_worker` description.
fn omp_extension_is_current(text: &str) -> bool {
    text.contains(&extension_fingerprint()) && !text.contains(OMP_RULE_DECLARATION)
}

/// `$CODEX_HOME`, or `~/.codex` when it is unset.
pub(crate) fn codex_home() -> Result<PathBuf, String> {
    let home = std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".codex")))
        .ok_or("cannot locate CODEX_HOME or HOME")?;
    crate::util::ensure_dir(&home).map_err(|e| {
        format!(
            "cannot create {}: {}",
            display_safe(&home.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })?;
    Ok(home)
}

/// Name of the per-worker Codex profile layer, or `None` for an install or
/// preview call that has no worker identity.
pub(crate) fn codex_profile_name(worker: &str, root: &Path) -> Option<String> {
    if worker.trim().is_empty() {
        return None;
    }
    Some(format!(
        "mx-{}",
        crate::util::slugify(&session_key(worker, root))
    ))
}

/// Write the profile layer Codex loads with `--profile`. It carries the
/// project trust entry; without it a fresh directory stops on "Trust this
/// folder?" and never runs the task. Returns the file that was written.
pub fn write_codex_profile(
    root: &Path,
    worker: &str,
    dir: &Path,
) -> Result<Option<PathBuf>, String> {
    let home = codex_home()?;
    write_codex_profile_in(&home, root, worker, dir)
}

/// Same as [`write_codex_profile`] with an explicit home, so tests never touch
/// the real `$CODEX_HOME`.
fn write_codex_profile_in(
    home: &Path,
    root: &Path,
    worker: &str,
    dir: &Path,
) -> Result<Option<PathBuf>, String> {
    let Some(profile) = codex_profile_name(worker, root) else {
        return Ok(None);
    };
    let file = home.join(format!("{}.config.toml", profile));
    let body = format!(
        "[projects.{}]\ntrust_level = \"trusted\"\n",
        toml_string(&dir.display().to_string())
    );
    crate::util::ensure_dir(home).map_err(|e| {
        format!(
            "cannot create {}: {}",
            display_safe(&home.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })?;
    atomic_write(&file, &body).map_err(|e| {
        format!(
            "cannot write {}: {}",
            display_safe(&file.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })?;
    Ok(Some(file))
}

/// Marker so re-installing updates our block instead of duplicating it.
const INSTRUCTIONS_BEGIN: &str = "<!-- mx:begin -->";
const INSTRUCTIONS_END: &str = "<!-- mx:end -->";

/// Tools advertised to every harness. `tools/list`, the Codex
/// `enabled_tools` blocks and the instructions all derive from this list.
pub const TOOL_NAMES: &[&str] = &[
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
pub const TOOL_DOCS: &[(&str, &str)] = &[
    (
        "spawn_worker",
        "`spawn_worker(name, task, harness?, model?, mx_tools?, directory?, objective?)` — start one worker in its own tmux session. It keeps running after your turn, so use it for work that must outlive the turn, for a different harness (`--harness`), or for a context window of its own.",
    ),
    (
        "spawn_team",
        "`spawn_team(workers[], objective?, directory?, mx_tools?)` — start a whole team from one spec: one call, one report naming which members started and which did not. Use it instead of calling `spawn_worker` in a loop when the work is a fan-out.",
    ),
    (
        "wait_workers",
        "`wait_workers(names?, objective?, parent?, timeout_seconds?)` — block, server-side, until the workers finish. Use it instead of polling `list_workers` in a loop.",
    ),
    (
        "list_workers",
        "`list_workers(objective?, parent?)` — list the workers with their status, harness, session and parent, as JSON.",
    ),
    (
        "list_models",
        "`list_models(harness?)` — the model names a harness offers, so a model pinned at spawn is one the harness actually has.",
    ),
    (
        "read_worker",
        "`read_worker(name, inbox?, since?, messages?)` — a worker's current terminal output, or with `inbox:true` the result lines it reported (each line returned once), or with `messages:true` what you sent it.",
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
pub const FEEDBACK_TOOL: &str = "report_feedback";

/// Longest server-side wait accepted by `wait_workers`.
pub const WAIT_WORKERS_MAX_SEC: u64 = 120;
/// Codex's per-call timeout must outlive the longest `wait_workers` request.
pub const TOOL_TIMEOUT_SEC: u64 = 130;

/// Opening line of the canonical capability text.
pub const CAPABILITY_TITLE: &str =
    "mx workers (an extra capability, alongside your normal subagents):";

/// The rule itself, naming no tools and no CLI syntax: a surface where the
/// tools are already in hand (an MCP tool description) states the decision and
/// nothing else, and one that must respect a restricted tool policy can render
/// this part verbatim without advertising tools the worker cannot call.
pub fn capability_rule_lines() -> Vec<String> {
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

/// How to start a worker from a shell, for a reader that may not have the mx
/// tools wired at all.
pub fn capability_cli_lines() -> Vec<String> {
    vec![
        "- Start one with:".to_string(),
        "    mx worker spawn --name NAME --harness HARNESS --task \"...\"".to_string(),
        "- HARNESS is claude, codex, prime, pi, omp, freepi, freebuff, fx, jcode or".to_string(),
        "  opencode; NAME is a short role name.".to_string(),
        "- Add `--mx-tools parent-only` to let it answer you and nothing else.".to_string(),
    ]
}

/// How to call the tools, and how to reach this text: only for surfaces whose
/// reader may actually see every tool name.
pub fn capability_tool_lines() -> Vec<String> {
    capability_tool_lines_for(&crate::policy::ToolPolicy::all())
}

/// The same section narrowed to `policy`.
///
/// A restricted worker must not read an inventory it cannot use: `tools/list`
/// serves only the allowed subset and every call to a hidden tool is refused, so
/// naming the full set is an invitation to burn its context on refusals. The
/// `wait_workers` advice is dropped for the same reason, and the Prime note only
/// applies to a reader that has the MCP tools at all.
pub fn capability_tool_lines_for(policy: &crate::policy::ToolPolicy) -> Vec<String> {
    let mut lines =
        vec!["- Tools available in this session, like the harness's own tools:".to_string()];
    for (name, doc) in TOOL_DOCS {
        if policy.allows(name) {
            lines.push(format!("  - {}", doc));
        }
    }
    lines.push(
        "  - `report_feedback(feedback, context?)` — report a problem, a missing capability or confusing behaviour to the human running mx; always available, even under a restricted tool policy."
            .to_string(),
    );
    if policy.is_unrestricted() {
        lines.push(
            "- Prime Agent reaches them through `await mcp.call_tool(\"mx\", name, args)`."
                .to_string(),
        );
    }
    lines.push(
        "- mx documents itself: `mx worker spawn --help` and".to_string(),
    );
    lines
        .push("  `mx worker --help` print the exact options, so read them before".to_string());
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
pub fn capability_lines_for(policy: &crate::policy::ToolPolicy) -> Vec<String> {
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
pub fn capability_rule_paragraph() -> String {
    paragraph_of(&capability_rule_lines())
}

/// One-line reminder for a harness that takes a single string and has no
/// project context file of its own (Codex `developer_instructions`). The
/// canonical title is dropped because this text already opens with the same
/// information, and the value must stay on one line: `toml_string` does not
/// escape newlines. The shell form is left out: the harness reading this has
/// the tools themselves.
pub fn prompt_note() -> String {
    let mut lines = capability_rule_lines();
    lines.extend(capability_tool_lines());
    format!("You have the mx worker tools. {}", paragraph_of(&lines))
}

pub fn instructions_text() -> String {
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
pub fn tool_names_missing_from_instructions() -> Vec<&'static str> {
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
pub fn instructions_body() -> String {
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
        .map(|name| format!("\"{}\"", name))
        .collect();
    names.push(format!("\"{}\"", FEEDBACK_TOOL));
    format!("[{}]", names.join(","))
}

pub fn write_instructions(root: &Path, file_name: &str) -> Result<PathBuf, String> {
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

pub struct McpSetup {
    pub args: Vec<String>,
    pub files: Vec<PathBuf>,
}

/// Prepare the MCP wiring for one worker session of `harness`.
///
/// `worker` is the session's own name; `parent` is the worker that spawned it.
/// They must stay distinct: `message_parent` targets the parent, `spawn_worker`
/// records this worker as the parent of its children.
///
/// `dir` is the worker's working directory. It is kept for harnesses that
/// resolve configuration relative to where they start. `socket` is the tmux
/// socket the worker lives on; harnesses that do not document environment
/// inheritance get it in argv so nested calls cannot drift to another server.
pub fn setup_in(
    root: &Path,
    harness: &str,
    worker: &str,
    parent: &str,
    dir: &Path,
    socket: &str,
    policy: &crate::policy::ToolPolicy,
) -> Result<McpSetup, String> {
    // One dispatch point. A harness mx does not know gets the empty default
    // rather than a guessed integration.
    crate::harness::HarnessKind::from_name(harness)
        .driver()
        .setup_mcp(&crate::harness::HarnessCtx::new(
            root, worker, parent, dir, socket, policy,
        ))
}

/// Prepare the MCP wiring for one worker of `harness`, honouring a plugin of
/// that name.
///
/// A plugin of kind `tool` or `harness` named `harness` with an `mcp` hook
/// takes over: the manifest `mcp` key selects the base wiring (`claude`,
/// `codex`, or the built-in `setup_in` for `none`/absent), then the hook argv
/// runs with the worker context on stdin. Without such a plugin this is
/// `setup_in` unchanged.
pub fn setup_for(
    root: &Path,
    cfg: &Config,
    harness: &str,
    worker: &str,
    parent: &str,
    dir: &Path,
    socket: &str,
    policy: &crate::policy::ToolPolicy,
) -> Result<McpSetup, String> {
    let plugin = cfg.plugins.get(harness).filter(|p| {
        p.enabled
            && matches!(
                p.kind,
                crate::plugin::Kind::Tool | crate::plugin::Kind::Harness
            )
            && p.hooks.mcp.is_some()
    });
    let Some(plugin) = plugin else {
        return setup_in(root, harness, worker, parent, dir, socket, policy);
    };
    let ctx = crate::harness::HarnessCtx::new(root, worker, parent, dir, socket, policy);
    let base = match plugin.mcp.as_deref() {
        Some("claude") => claude_setup(&ctx)?,
        Some("codex") => codex_setup(&ctx)?,
        // `validate` rejects any other value; `none`/absent is the built-in.
        Some("none") | None => setup_in(root, harness, worker, parent, dir, socket, policy)?,
        Some(other) => {
            return Err(format!(
                "plugin `{}` has unknown mcp `{}` (known: claude, codex, none)",
                plugin.name,
                display_safe(other, false)
            ))
        }
    };
    let argv = plugin.hooks.mcp.as_ref().expect("filtered above");
    let shown = display_safe(&argv[0], false);
    let request = crate::worker::hook_request("mcp", &ctx);
    let hook_args = match crate::worker::run_hook_line(argv, &request, root) {
        Ok((Some(0), line)) => crate::worker::parse_hook_args(line.trim(), "mcp", &argv[0]),
        Ok((code, _)) => {
            remove_base_wiring(&base);
            return Err(format!(
                "mcp hook `{}` exited with {}",
                shown,
                code.map(|c| c.to_string())
                    .unwrap_or_else(|| "no code".into())
            ));
        }
        Err(e) => {
            remove_base_wiring(&base);
            return Err(format!("mcp hook `{}`: {}", shown, e));
        }
    };
    let hook_args = match hook_args {
        Ok(args) => args,
        Err(e) => {
            // The base wiring was already written: a hook that refuses must not
            // leave an orphan config file behind.
            remove_base_wiring(&base);
            return Err(e);
        }
    };
    let mut base = base;
    base.args.extend(hook_args);
    Ok(base)
}

/// Remove the files a base wiring wrote, so a hook that refuses leaves nothing
/// behind. Best-effort: a missing file is not an error. `files` covers the
/// `setup_in` bases (prime/pi/omp/…); `--mcp-config=` covers claude/codex.
fn remove_base_wiring(setup: &McpSetup) {
    for file in &setup.files {
        let _ = std::fs::remove_file(file);
    }
    for arg in &setup.args {
        if let Some(path) = arg.strip_prefix("--mcp-config=") {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Claude Code reads MCP servers from `--mcp-config`, and
/// `--strict-mcp-config` keeps a worker's toolset deterministic: no project
/// `.mcp.json` approval prompt can stall a fresh session. Identity travels in
/// argv because an MCP child's environment is not part of Claude's documented
/// contract.
pub(crate) fn claude_setup(ctx: &crate::harness::HarnessCtx) -> Result<McpSetup, String> {
    let mx_s = ctx.mx();
    let file = crate::util::project_state_dir(ctx.root)
        .join("mcp")
        .join(format!(
            "claude-{}.json",
            crate::util::slugify(&session_key(ctx.worker, ctx.root))
        ));
    if let Some(parent_dir) = file.parent() {
        crate::util::ensure_dir(parent_dir).map_err(|e| {
            format!(
                "cannot create {}: {}",
                display_safe(&parent_dir.display().to_string(), false),
                display_safe(&e.to_string(), false)
            )
        })?;
    }
    atomic_write(
        &file,
        &claude_mcp_json(&mx_s, ctx.root, ctx.worker, ctx.parent, ctx.socket),
    )
    .map_err(|e| {
        format!(
            "cannot write {}: {}",
            display_safe(&file.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })?;
    Ok(McpSetup {
        args: vec![
            // `=` form: both flags are variadic, so a separate value makes
            // Claude swallow the task prompt as another entry.
            format!("--mcp-config={}", file.display()),
            "--strict-mcp-config".into(),
            "--allowedTools=mcp__mx__*".into(),
        ],
        files: vec![file],
    })
}

/// Prime Agent reads `mcpServers` from its *user-level* settings only: project
/// settings are loaded but `mcp_servers` is nulled there so a checkout cannot
/// select a process. The worker identity therefore rides in `env` references
/// that Prime resolves against the worker's own environment when it spawns the
/// server.
pub(crate) fn prime_setup(ctx: &crate::harness::HarnessCtx) -> Result<McpSetup, String> {
    let mx_s = ctx.mx();
    let file = prime_settings_path()?;
    if let Some(parent_dir) = file.parent() {
        crate::util::ensure_dir(parent_dir).map_err(|e| {
            format!(
                "cannot create {}: {}",
                display_safe(&parent_dir.display().to_string(), false),
                display_safe(&e.to_string(), false)
            )
        })?;
    }
    // User-level file shared by every project: a global lock serialises the
    // read-merge-write across processes.
    let _lock = lock_config(&file, true)?;
    let existing = read_or_empty(&file)?;
    let body = merge_prime_settings(&existing, &mx_s).map_err(|e| {
        format!(
            "cannot update {}: {}",
            display_safe(&file.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })?;
    atomic_write(&file, &body).map_err(|e| {
        format!(
            "cannot write {}: {}",
            display_safe(&file.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })?;
    Ok(McpSetup {
        args: vec![],
        files: vec![file],
    })
}

/// The mx server must run as a child of this worker's session so it inherits
/// MX_AGENT and records the right parent. That requires a per-invocation
/// config, which makes Codex run embedded: say so explicitly with `--no-daemon`
/// to avoid the shared-server warning. A worker also gets a private profile
/// layer carrying the project trust entry that suppresses Codex's "Trust this
/// folder?" prompt: no launch flag disables that prompt, and a `-c` override was
/// not enough. The file is written by the launch path (worker::spawn), so
/// install and inspection never touch the user's CODEX_HOME.
pub(crate) fn codex_setup(ctx: &crate::harness::HarnessCtx) -> Result<McpSetup, String> {
    let mx_s = ctx.mx();
    let profile = codex_profile_name(ctx.worker, ctx.root);
    let profile_args = match profile {
        Some(name) => vec!["--profile".into(), name],
        None => vec![],
    };
    let socket_arg = if ctx.socket.trim().is_empty() {
        String::new()
    } else {
        format!(",\"--socket\",{}", toml_string(ctx.socket))
    };
    let args = format!(
        // No `env` table: MCP servers must inherit the worker's environment so
        // MX_AGENT (the parent) survives. Declaring env replaces it, which
        // silently flattened the tree.
        // `default_tools_approval_mode = "approve"` only matters when the worker
        // runs with an approval policy that can prompt. A worker launched with
        // `-a never` (mx's default) never asks.
        "mcp_servers.mx={{command={},args=[\"mcp\"{},\"--self\",{}{}],startup_timeout_sec=10,tool_timeout_sec={},enabled_tools={},default_tools_approval_mode=\"approve\"}}",
        toml_string(&mx_s),
        socket_arg,
        toml_string(ctx.worker),
        if ctx.parent.trim().is_empty() {
            String::new()
        } else {
            format!(",\"--parent\",{}", toml_string(ctx.parent))
        },
        TOOL_TIMEOUT_SEC,
        enabled_tools_toml(ctx.policy),
    );
    Ok(McpSetup {
        args: [
            vec!["--no-daemon".into()],
            profile_args,
            vec![
                "-c".into(),
                args,
                "-c".into(),
                "approval_policy=\"never\"".into(),
            ],
        ]
        .concat(),
        files: vec![],
    })
}

/// OMP loads a native TypeScript extension in-process: exact tool names and no
/// JSON-RPC bridge. The extension declares the mx tools' approval policies
/// itself.
///
/// Always pass -e: OMP only discovers .omp/extensions from its cwd, and a worker
/// may run in a different directory. OMP already deduplicates extension paths by
/// realpath.
pub(crate) fn omp_setup(ctx: &crate::harness::HarnessCtx) -> Result<McpSetup, String> {
    let mx_s = ctx.mx();
    let installed = ctx.root.join(".omp").join("extensions").join("mx-omp.ts");
    // A copy written by an older mx keeps advertising the tool schema of that
    // binary: an upgrade would leave workers without the new arguments (mx_tools)
    // forever. Refresh a stale copy in place; when the project is
    // read-only the spawn still proceeds with the private copy below, and "mx
    // install omp" is the repair.
    if installed.exists() {
        let fresh = std::fs::read_to_string(&installed)
            .map(|text| omp_extension_is_current(&text))
            .unwrap_or(false);
        // The tracked copy is refreshed with the sentinel body, never with this
        // machine's binary path: a spawn must not rewrite a file the repository
        // tracks with a machine-specific absolute path. The template falls back
        // to `mx` on PATH while the sentinel is intact.
        let usable = fresh || atomic_write(&installed, &omp_extension_tracked_body()).is_ok();
        if usable {
            return Ok(McpSetup {
                args: vec!["-e".into(), installed.display().to_string()],
                files: vec![installed],
            });
        }
    }
    let dir = crate::util::project_state_dir(ctx.root).join("omp");
    crate::util::ensure_dir(&dir).map_err(|e| {
        format!(
            "cannot create {}: {}",
            display_safe(&dir.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })?;
    let file = dir.join("mx-omp.ts");
    atomic_write(&file, &omp_extension_body(&mx_s)).map_err(|e| {
        format!(
            "cannot write {}: {}",
            display_safe(&file.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })?;
    Ok(McpSetup {
        args: vec!["-e".into(), file.display().to_string()],
        files: vec![file],
    })
}

/// Pi discovers `.pi/mcp.json` in a trusted project and also lets an extension
/// register a server for the current session. The project file makes
/// `pi mcp list` work; the explicitly loaded extension carries this worker's own
/// --self/--parent and still works when Pi runs from a subdirectory or before
/// the project is trusted.
pub(crate) fn pi_setup(ctx: &crate::harness::HarnessCtx) -> Result<McpSetup, String> {
    let mx_s = ctx.mx();
    let dir = crate::util::project_state_dir(ctx.root).join("pi");
    crate::util::ensure_dir(&dir).map_err(|e| {
        format!(
            "cannot create {}: {}",
            display_safe(&dir.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })?;
    let file = dir.join("mx-pi.ts");
    write_pi_extension(&file, &mx_s)?;
    let mcp_file = write_pi_mcp_config(ctx.root, &mx_s)?;
    Ok(McpSetup {
        args: vec!["-e".into(), file.display().to_string()],
        files: vec![file, mcp_file],
    })
}

/// Path Pi reads for project-scoped MCP servers, relative to the project root.
const PI_MCP_FILE: &str = ".pi/mcp.json";

/// Path freebuff reads for project MCP servers. It scans `.agents` directories
/// (this project, its parent, then `$HOME`) for a `mcp.json`.
const FREEBUFF_MCP_FILE: &str = ".agents/mcp.json";

pub(crate) fn write_pi_extension(path: &Path, mx: &str) -> Result<(), String> {
    // Pi loads this file with -e; the placeholder only needs JavaScript
    // string escaping, not shell quoting.
    let body = include_str!("../tools/mx-pi.ts").replacen(
        "__MX_BIN__",
        &mx.replace('\\', "\\\\").replace('"', "\\\""),
        1,
    );
    atomic_write(path, &body).map_err(|e| {
        format!(
            "cannot write {}: {}",
            display_safe(&path.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })
}

/// The shared project entry. Pi expands `${VAR}` in `env` values, not in
/// `args`, so identity stays implicit here: the stdio transport inherits the
/// worker's environment, and `mx mcp` falls back to MX_AGENT/MX_PARENT.
fn pi_mcp_entry(mx: &str, root: &Path) -> Json {
    let root_s = root.display().to_string();
    Json::Object(vec![
        ("command".into(), Json::String(mx.to_string())),
        (
            "args".into(),
            Json::Array(vec![
                Json::String("mcp".into()),
                Json::String("--root".into()),
                Json::String(root_s.clone()),
            ]),
        ),
        ("cwd".into(), Json::String(root_s)),
        ("exposure".into(), Json::String("direct".into())),
        ("timeout".into(), Json::Number(TOOL_TIMEOUT_SEC.to_string())),
        (
            "description".into(),
            Json::String(
                "mx workers: spawn, wait for, list, read, message and update persistent tmux sessions"
                    .into(),
            ),
        ),
    ])
}

/// Add or refresh the `mx` entry in the project `.pi/mcp.json`, keeping every
/// other server and top-level key. The file is user-owned, so invalid JSON is
/// reported instead of replaced.
pub(crate) fn write_pi_mcp_config(root: &Path, mx: &str) -> Result<PathBuf, String> {
    let path = root.join(PI_MCP_FILE);
    if let Some(dir) = path.parent() {
        crate::util::ensure_dir(dir).map_err(|e| {
            format!(
                "cannot create {}: {}",
                display_safe(&dir.display().to_string(), false),
                display_safe(&e.to_string(), false)
            )
        })?;
    }
    // Project file: sidecar lock guards the read-merge-write.
    let _lock = lock_config(&path, false)?;
    let existing = read_or_empty(&path)?;
    let mut parsed = if existing.trim().is_empty() {
        Json::Object(Vec::new())
    } else {
        Json::parse(&existing).map_err(|e| {
            format!(
                "{}: {}",
                display_safe(&path.display().to_string(), false),
                display_safe(&e, false)
            )
        })?
    };
    let top = parsed.as_object_mut().ok_or_else(|| {
        format!(
            "{}: expected a JSON object",
            display_safe(&path.display().to_string(), false)
        )
    })?;
    let servers = match object_get_mut(top, "mcpServers") {
        Some(value) => value.as_object_mut().ok_or_else(|| {
            format!(
                "{}: expected \"mcpServers\" to be an object",
                display_safe(&path.display().to_string(), false)
            )
        })?,
        None => {
            top.push(("mcpServers".into(), Json::Object(Vec::new())));
            object_get_mut(top, "mcpServers")
                .and_then(Json::as_object_mut)
                .expect("mcpServers was just inserted as an object")
        }
    };
    let entry = pi_mcp_entry(mx, root);
    match object_get_mut(servers, "mx") {
        Some(slot) => *slot = entry,
        None => servers.push(("mx".into(), entry)),
    }
    let body = format!("{}\n", json_pretty(&parsed, 0));
    atomic_write(&path, &body).map_err(|e| {
        format!(
            "cannot write {}: {}",
            display_safe(&path.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })?;
    Ok(path)
}

fn object_get_mut<'a>(items: &'a mut [(String, Json)], key: &str) -> Option<&'a mut Json> {
    items.iter_mut().find(|(k, _)| k == key).map(|(_, v)| v)
}

/// Where free-pi keeps its agent state. The CLI hardcodes the path next to its
/// own home, so mx must not invent one: `$HOME/.free-pi/agent` holds the MCP
/// server list, the settings and the project trust store.
pub(crate) fn freepi_agent_dir() -> PathBuf {
    crate::util::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".free-pi")
        .join("agent")
}

/// freebuff's credential file, under the directory its launcher uses for
/// everything else (binary, logs, `credentials.json`).
pub(crate) fn freebuff_credentials_path() -> PathBuf {
    let dir = std::env::var_os("FREEBUFF_CONFIG_DIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            crate::util::config_dir()
                .parent()
                .map(|parent| parent.join("manicode"))
                .unwrap_or_else(|| PathBuf::from(".config/manicode"))
        });
    dir.join("credentials.json")
}

/// free-pi reads project resources (`.pi/mcp.json`, extensions, settings) only
/// after the folder is trusted, and a worker inside tmux cannot answer the
/// trust prompt: the pane would sit on it forever. Record the answer the user
/// would give when launching mx in their own checkout.
pub(crate) fn trust_freepi_project(root: &Path) -> Result<PathBuf, String> {
    trust_freepi_project_in(&freepi_agent_dir(), root)
}

/// The trust write, with the agent directory named explicitly so a test never
/// touches the real `$HOME`.
fn trust_freepi_project_in(agent_dir: &Path, root: &Path) -> Result<PathBuf, String> {
    let path = agent_dir.join("trust.json");
    let key = std::fs::canonicalize(root)
        .unwrap_or_else(|_| root.to_path_buf())
        .display()
        .to_string();
    // User-level trust store shared across projects: global lock.
    let _lock = lock_config(&path, true)?;
    let existing = read_or_empty(&path)?;
    let mut parsed = if existing.trim().is_empty() {
        Json::Object(Vec::new())
    } else {
        // The store is `{path: true|false|null}`. Anything else is a file mx
        // does not understand; leave it alone rather than replace it.
        Json::parse(&existing).map_err(|e| {
            format!(
                "{}: {}",
                display_safe(&path.display().to_string(), false),
                display_safe(&e, false)
            )
        })?
    };
    let entries = parsed.as_object_mut().ok_or_else(|| {
        format!(
            "{}: expected a JSON object",
            display_safe(&path.display().to_string(), false)
        )
    })?;
    if entries
        .iter()
        .any(|(k, v)| k == &key && v.as_bool() == Some(true))
    {
        return Ok(path);
    }
    match object_get_mut(entries, &key) {
        Some(slot) => *slot = Json::Bool(true),
        None => entries.push((key, Json::Bool(true))),
    }
    // free-pi writes this file sorted; match it so a later edit is a one-line
    // diff instead of a reshuffle.
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    if let Some(dir) = path.parent() {
        crate::util::ensure_dir(dir).map_err(|e| {
            format!(
                "cannot create {}: {}",
                display_safe(&dir.display().to_string(), false),
                display_safe(&e.to_string(), false)
            )
        })?;
    }
    let body = format!("{}\n", json_pretty(&parsed, 0));
    atomic_write(&path, &body).map_err(|e| {
        format!(
            "cannot write {}: {}",
            display_safe(&path.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })?;
    Ok(path)
}

/// free-pi's wiring. MCP is the whole integration: free-pi rejects `-e` and
/// `--append-system-prompt` before Pi's parser runs, so the extension Pi loads
/// is unavailable here, and the project MCP file is what carries the tools.
pub(crate) fn freepi_setup(ctx: &crate::harness::HarnessCtx) -> Result<McpSetup, String> {
    let file = write_pi_mcp_config(ctx.root, &ctx.mx())?;
    // Written on every launch: a user who declines once, or a fresh checkout
    // that never answered, must not leave every worker stuck at the prompt.
    let trust = trust_freepi_project(ctx.root)?;
    Ok(McpSetup {
        args: vec![],
        files: vec![file, trust],
    })
}

/// freebuff's MCP file lives in `.agents/mcp.json`, the only place its loader
/// reads project servers from. `--trust-agents` (see the shipped harness
/// config) is what skips its trust prompt.
pub(crate) fn write_freebuff_mcp_config(root: &Path, mx: &str) -> Result<PathBuf, String> {
    let path = root.join(FREEBUFF_MCP_FILE);
    if let Some(dir) = path.parent() {
        crate::util::ensure_dir(dir).map_err(|e| {
            format!(
                "cannot create {}: {}",
                display_safe(&dir.display().to_string(), false),
                display_safe(&e.to_string(), false)
            )
        })?;
    }
    // Project file: sidecar lock guards the read-merge-write.
    let _lock = lock_config(&path, false)?;
    let existing = read_or_empty(&path)?;
    let mut parsed = if existing.trim().is_empty() {
        Json::Object(Vec::new())
    } else {
        Json::parse(&existing).map_err(|e| {
            format!(
                "{}: {}",
                display_safe(&path.display().to_string(), false),
                display_safe(&e, false)
            )
        })?
    };
    let top = parsed.as_object_mut().ok_or_else(|| {
        format!(
            "{}: expected a JSON object",
            display_safe(&path.display().to_string(), false)
        )
    })?;
    let servers = match object_get_mut(top, "mcpServers") {
        Some(value) => value.as_object_mut().ok_or_else(|| {
            format!(
                "{}: expected \"mcpServers\" to be an object",
                display_safe(&path.display().to_string(), false)
            )
        })?,
        None => {
            top.push(("mcpServers".into(), Json::Object(Vec::new())));
            object_get_mut(top, "mcpServers")
                .and_then(Json::as_object_mut)
                .expect("mcpServers was just inserted as an object")
        }
    };
    let entry = freebuff_mcp_entry(mx, root);
    match object_get_mut(servers, "mx") {
        Some(slot) => *slot = entry,
        None => servers.push(("mx".into(), entry)),
    }
    let body = format!("{}\n", json_pretty(&parsed, 0));
    atomic_write(&path, &body).map_err(|e| {
        format!(
            "cannot write {}: {}",
            display_safe(&path.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })?;
    Ok(path)
}

/// freebuff's stdio entry. Its schema is strict: `type`, `command`, `args` and
/// `env` only, no `cwd` and no `timeout`. Identity stays implicit in the
/// environment the worker already exports.
fn freebuff_mcp_entry(mx: &str, root: &Path) -> Json {
    Json::Object(vec![
        ("type".into(), Json::String("stdio".into())),
        ("command".into(), Json::String(mx.to_string())),
        (
            "args".into(),
            Json::Array(vec![
                Json::String("mcp".into()),
                Json::String("--root".into()),
                Json::String(root.display().to_string()),
            ]),
        ),
        ("env".into(), Json::Object(Vec::new())),
    ])
}

pub(crate) fn freebuff_setup(ctx: &crate::harness::HarnessCtx) -> Result<McpSetup, String> {
    let file = write_freebuff_mcp_config(ctx.root, &ctx.mx())?;
    Ok(McpSetup {
        args: vec![],
        files: vec![file],
    })
}

/// fx's user-level MCP file, honouring `$FX_HOME` like the CLI does.
pub(crate) fn fx_mcp_path() -> Result<PathBuf, String> {
    if let Some(home) = std::env::var_os("FX_HOME").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(home).join("mcp.json"));
    }
    crate::util::home_dir()
        .map(|home| home.join(".fx").join("mcp.json"))
        .ok_or_else(|| "cannot locate HOME or FX_HOME".to_string())
}

/// Where a harness's mx MCP wiring lives, for `mx doctor`. Read-only: returns
/// the path the matching `*_setup` would touch, without creating or writing
/// anything. `None` = wiring is per-worker / launch-arg / profile based, so
/// there is no single project or user file whose presence means "wired".
pub(crate) fn mcp_wiring_path(
    root: &Path,
    kind: crate::harness::HarnessKind,
) -> Option<(&'static str, PathBuf)> {
    use crate::harness::HarnessKind::*;
    Some(match kind {
        // Per-worker file under the state dir, passed with --mcp-config.
        Claude | Codex | Custom => return None,
        // `mx install` writes the project file a plain session loads, so that
        // is the path doctor probes (not the per-worker `.opencode` file).
        Opencode => ("project", root.join("opencode.json")),
        Unharnessed => ("project", root.join(".unharnessed").join("settings.json")),
        // User-level settings file, env: PRIME_AGENT_CODING_AGENT_DIR,
        // PI_CODING_AGENT_DIR, else ~/.prime/agent/settings.json.
        Prime => ("user", prime_settings_path().ok()?),
        // User-level mcp.json, env: FX_HOME, else ~/.fx/mcp.json.
        Fx => ("user", fx_mcp_path().ok()?),
        // Project files, relative to the project root.
        Pi | Freepi => ("project", root.join(PI_MCP_FILE)),
        Freebuff => ("project", root.join(FREEBUFF_MCP_FILE)),
        Jcode => ("project", root.join(".jcode").join("mcp.json")),
        // Primary copy only; the private fallback in the state dir
        // (<state>/omp/mx-omp.ts) is deliberately not probed.
        Omp => ("project", root.join(".omp").join("extensions").join("mx-omp.ts")),
    })
}

/// Merge an `mx` server into an `mcpServers` document, keeping every other
/// server and top-level key. The file is user-owned, so invalid JSON is
/// reported instead of replaced.
fn merge_mcp_server(path: &Path, user_level: bool, entry: Json) -> Result<PathBuf, String> {
    if let Some(dir) = path.parent() {
        crate::util::ensure_dir(dir).map_err(|e| {
            format!(
                "cannot create {}: {}",
                display_safe(&dir.display().to_string(), false),
                display_safe(&e.to_string(), false)
            )
        })?;
    }
    // Hold the per-file lock (global for a user-level file) across the
    // read-merge-write so concurrent spawns cannot lose each other's entry.
    let _lock = lock_config(path, user_level)?;
    let existing = read_or_empty(path)?;
    let mut parsed = if existing.trim().is_empty() {
        Json::Object(Vec::new())
    } else {
        Json::parse(&existing).map_err(|e| {
            format!(
                "{}: {}",
                display_safe(&path.display().to_string(), false),
                display_safe(&e, false)
            )
        })?
    };
    let top = parsed.as_object_mut().ok_or_else(|| {
        format!(
            "{}: expected a JSON object",
            display_safe(&path.display().to_string(), false)
        )
    })?;
    let servers = match object_get_mut(top, "mcpServers") {
        Some(value) => value.as_object_mut().ok_or_else(|| {
            format!(
                "{}: expected \"mcpServers\" to be an object",
                display_safe(&path.display().to_string(), false)
            )
        })?,
        None => {
            top.push(("mcpServers".into(), Json::Object(Vec::new())));
            object_get_mut(top, "mcpServers")
                .and_then(Json::as_object_mut)
                .expect("mcpServers was just inserted as an object")
        }
    };
    match object_get_mut(servers, "mx") {
        Some(slot) => *slot = entry,
        None => servers.push(("mx".into(), entry)),
    }
    let body = format!("{}\n", json_pretty(&parsed, 0));
    atomic_write(path, &body).map_err(|e| {
        format!(
            "cannot write {}: {}",
            display_safe(&path.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })?;
    Ok(path.to_path_buf())
}

/// fx's entry. fx gives an MCP child a *minimal* environment (HOME, PATH,
/// PWD, TERM, USER), so identity cannot be inherited: `${VAR}` in an `env`
/// value is expanded by fx's own loader from the fx process's environment,
/// which is the worker's. `:-` keeps a standalone fx (no mx variables) from
/// failing the whole server on a missing reference.
fn fx_mcp_entry(mx: &str) -> Json {
    let env_var = |name: &str| (name.to_string(), Json::String(format!("${{{name}:-}}")));
    Json::Object(vec![
        ("command".into(), Json::String(mx.to_string())),
        ("args".into(), Json::Array(vec![Json::String("mcp".into())])),
        (
            "env".into(),
            Json::Object(vec![
                env_var("MX_AGENT"),
                env_var("MX_PARENT"),
                env_var("MX_PROJECT"),
                env_var("MX_TMUX_SOCKET"),
            ]),
        ),
    ])
}

/// fx reads user-level servers from `~/.fx/mcp.json`; its project `.mcp.json`
/// servers need an interactive approval, and the global file wins a name
/// collision, so the worker entry belongs here.
pub(crate) fn fx_setup(ctx: &crate::harness::HarnessCtx) -> Result<McpSetup, String> {
    let file = merge_mcp_server(&fx_mcp_path()?, true, fx_mcp_entry(&ctx.mx()))?;
    Ok(McpSetup {
        args: vec![],
        files: vec![file],
    })
}

/// jcode's entry. jcode forwards its environment to the stdio child, so
/// identity stays implicit in MX_AGENT and MX_PARENT.
fn jcode_mcp_entry(mx: &str) -> Json {
    Json::Object(vec![
        ("command".into(), Json::String(mx.to_string())),
        ("args".into(), Json::Array(vec![Json::String("mcp".into())])),
        ("env".into(), Json::Object(Vec::new())),
    ])
}

/// jcode reads project-local servers from `.jcode/mcp.json`. The daemon socket
/// is isolated per worker by the driver's spawn plan; the shared default daemon
/// would hand every worker the identity of whichever client started it.
pub(crate) fn jcode_setup(ctx: &crate::harness::HarnessCtx) -> Result<McpSetup, String> {
    let file = merge_mcp_server(
        &ctx.root.join(".jcode").join("mcp.json"),
        false,
        jcode_mcp_entry(&ctx.mx()),
    )?;
    Ok(McpSetup {
        args: vec![],
        files: vec![file],
    })
}

/// `$XDG_CONFIG_HOME/opencode`, else `~/.config/opencode`.
///
/// The one directory OpenCode reads both `opencode.json` and `auth.json` from,
/// so the install path and the doctor login check cannot disagree.
pub(crate) fn opencode_config_home() -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| crate::util::home_dir().map(|home| home.join(".config")))
        .unwrap_or_else(|| PathBuf::from(".config"));
    base.join("opencode")
}

/// OpenCode's entry.
///
/// Two things differ from every other harness here. The server list lives
/// under `mcp.servers`, not `mcpServers`, and the entry is shared by every
/// worker of a project: OpenCode replaces a same-named server wholesale, so a
/// per-worker `--self NAME` baked into `command` would send every later worker
/// to the first one's identity. Identity therefore rides in `environment`,
/// which each worker's own process fills in, and `command` carries only
/// `--root`.
fn opencode_mcp_entry(mx: &str, root: &Path, dir: &Path) -> Json {
    let env_var = |name: &str| (name.to_string(), Json::String(format!("{{env:{name}}}")));
    Json::Object(vec![
        ("type".into(), Json::String("local".into())),
        (
            "command".into(),
            Json::Array(vec![
                Json::String(mx.to_string()),
                Json::String("mcp".into()),
                Json::String("--root".into()),
                Json::String(root.display().to_string()),
            ]),
        ),
        // The directory the worker works in, which is where OpenCode looks for
        // configuration: a worker started with `-d DIR` in another tree must
        // still resolve this entry.
        ("cwd".into(), Json::String(dir.display().to_string())),
        (
            "environment".into(),
            Json::Object(vec![
                // `{env:NAME}` is substituted by OpenCode from its own
                // environment, which is the worker's: a spawn exports all of
                // these, and a plain `opencode` session has none of them, so
                // the reference resolves empty instead of failing the server.
                env_var("MX_PROJECT"),
                env_var("MX_AGENT"),
                env_var("MX_PARENT"),
                env_var("MX_TMUX_SOCKET"),
                env_var("MX_TOOLS"),
            ]),
        ),
        // `wait_workers` blocks server-side for up to 120 s, so a shorter
        // per-server timeout would abort a call the tool would have answered.
        (
            "timeout".into(),
            Json::Number((TOOL_TIMEOUT_SEC * 1000).to_string()),
        ),
        // OpenCode routes MCP calls through Code Mode by default, which costs
        // an extra model round trip and hides the tools from `tools/list`.
        ("codemode".into(), Json::Bool(false)),
    ])
}

/// Merge the `mx` server into OpenCode's `mcp.servers` table.
///
/// Every other top-level key and every other server is preserved: this is the
/// user's config, and OpenCode replaces a same-named server wholesale rather
/// than merging it, so the entry is written complete on every launch.
fn merge_opencode_config(existing: &str, entry: Json) -> Result<String, String> {
    let mut value = if existing.trim().is_empty() {
        Json::Object(Vec::new())
    } else {
        Json::parse(existing).map_err(|e| display_safe(&e, false))?
    };
    let Json::Object(top) = &mut value else {
        return Err("opencode.json must contain a JSON object".to_string());
    };
    let mcp = match top.iter().position(|(k, _)| k == "mcp") {
        Some(i) => match &mut top[i].1 {
            Json::Object(items) => items,
            _ => return Err("the mcp setting must be a JSON object".to_string()),
        },
        None => {
            top.push(("mcp".to_string(), Json::Object(Vec::new())));
            match &mut top.last_mut().unwrap().1 {
                Json::Object(items) => items,
                _ => unreachable!(),
            }
        }
    };
    let servers = match mcp.iter().position(|(k, _)| k == "servers") {
        Some(i) => match &mut mcp[i].1 {
            Json::Object(items) => items,
            _ => return Err("the mcp.servers setting must be a JSON object".to_string()),
        },
        None => {
            mcp.push(("servers".to_string(), Json::Object(Vec::new())));
            match &mut mcp.last_mut().unwrap().1 {
                Json::Object(items) => items,
                _ => unreachable!(),
            }
        }
    };
    match servers.iter().position(|(k, _)| k == "mx") {
        Some(i) => servers[i].1 = entry,
        None => servers.push(("mx".to_string(), entry)),
    }
    let mut body = value.to_json_pretty();
    body.push('\n');
    Ok(body)
}

/// The project config OpenCode loads with the highest precedence. A worker's
/// own server entry goes here, never in the shared `opencode.json` beside it.
const OPENCODE_PROJECT_CONFIG: &str = ".opencode/opencode.json";

/// OpenCode has no per-launch flag for an MCP server: it reads `opencode.json`
/// from the directory it starts in and from `.opencode/opencode.json`, which
/// takes precedence over the direct file. The per-worker wiring writes that
/// second file, so a worker gets its own server entry without touching the
/// project's shared `opencode.json` — and the entry is identical for every
/// worker anyway, since identity travels through the environment.
pub(crate) fn opencode_setup(ctx: &crate::harness::HarnessCtx) -> Result<McpSetup, String> {
    // OpenCode reads the configuration of the directory it starts in and does
    // not walk up (measured on 2.3.2: a worker in `sub/dir` sees no
    // `opencode.json` at the project root), so the file belongs beside the
    // worker's own working directory: `-d DIR` may point anywhere.
    let file = ctx.dir.join(OPENCODE_PROJECT_CONFIG);
    write_opencode_config(&file, &ctx.mx(), ctx.root, ctx.dir)?;
    Ok(McpSetup {
        args: vec![],
        files: vec![file],
    })
}

/// Write one OpenCode configuration file, keeping every other key and server.
///
/// Shared by the per-worker wiring and `mx install opencode`: both produce the
/// same document. No identity is baked in, because OpenCode replaces a
/// same-named server wholesale and the entry is shared: it points at
/// `{env:...}`, which each worker's own environment fills in.
pub(crate) fn write_opencode_config(
    file: &Path,
    mx: &str,
    root: &Path,
    dir: &Path,
) -> Result<(), String> {
    crate::util::ensure_dir(file.parent().expect("a config path has a parent")).map_err(|e| {
        format!(
            "cannot create {}: {}",
            display_safe(&file.parent().unwrap().display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })?;
    // Project file: sidecar lock guards the read-merge-write.
    let _lock = lock_config(file, false)?;
    let existing = read_or_empty(file)?;
    let body = merge_opencode_config(&existing, opencode_mcp_entry(mx, root, dir))?;
    atomic_write(file, &body).map_err(|e| {
        format!(
            "cannot write {}: {}",
            display_safe(&file.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })
}

/// `$UNHARNESSED_CODING_AGENT_DIR`, else `~/.unharnessed`.
///
/// The one directory Unharnessed reads `settings.json` and `auth.json` from,
/// so the per-worker wiring and the doctor login check cannot disagree.
pub(crate) fn unharnessed_agent_dir() -> PathBuf {
    std::env::var_os("UNHARNESSED_CODING_AGENT_DIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| crate::util::home_dir().map(|home| home.join(".unharnessed")))
        .unwrap_or_else(|| PathBuf::from(".unharnessed"))
}

/// Unharnessed's `mx` entry.
///
/// Unharnessed gives a stdio MCP child a *minimal* environment (HOME, PATH,
/// PWD, TERM, USER, ...) and forwards only the variables an entry references
/// explicitly, with no `:-` default: a reference to an absent variable makes
/// the server refuse to start. Identity therefore cannot ride in the
/// environment the way it does for OpenCode or fx, and it is baked into argv
/// instead (`--self`, `--parent`, `--socket`), exactly as Claude does. The
/// entry is written per worker into that worker's own `.unharnessed/settings.json`
/// (see [`unharnessed_setup`]), so the baked identity is always the worker
/// that is launching.
fn unharnessed_mcp_entry(mx: &str, args: &[String]) -> Json {
    Json::Object(vec![
        ("type".into(), Json::String("stdio".into())),
        ("command".into(), Json::String(mx.to_string())),
        (
            "args".into(),
            Json::Array(args.iter().map(|a| Json::String(a.clone())).collect()),
        ),
    ])
}

/// Unharnessed discovers `.unharnessed/settings.json` by walking up from the
/// directory it starts in, so the per-worker entry is written into the
/// worker's own working directory: a worker started with `-d DIR` in another
/// tree gets its own server entry there, and the project's shared file (if
/// any) is left alone.
pub(crate) fn unharnessed_setup(ctx: &crate::harness::HarnessCtx) -> Result<McpSetup, String> {
    let file = ctx.dir.join(".unharnessed").join("settings.json");
    let args = identity_args(ctx.root, ctx.worker, ctx.parent, ctx.socket);
    let entry = unharnessed_mcp_entry(&ctx.mx(), &args);
    let path = merge_mcp_server(&file, false, entry)?;
    Ok(McpSetup {
        args: vec![],
        files: vec![path],
    })
}

/// Two-space JSON, matching what `pi mcp add` writes. Kept local because the
/// registry serializer is deliberately compact for line-framed output.
fn json_pretty(value: &Json, depth: usize) -> String {
    let pad = "  ".repeat(depth + 1);
    let close = "  ".repeat(depth);
    match value {
        Json::Array(items) if items.is_empty() => "[]".to_string(),
        Json::Array(items) => format!(
            "[\n{}{}\n{}]",
            pad,
            items
                .iter()
                .map(|v| json_pretty(v, depth + 1))
                .collect::<Vec<_>>()
                .join(&format!(",\n{}", pad)),
            close
        ),
        Json::Object(items) if items.is_empty() => "{}".to_string(),
        Json::Object(items) => format!(
            "{{\n{}{}\n{}}}",
            pad,
            items
                .iter()
                .map(|(k, v)| format!(
                    "{}: {}",
                    registry::json_string(k),
                    json_pretty(v, depth + 1)
                ))
                .collect::<Vec<_>>()
                .join(&format!(",\n{}", pad)),
            close
        ),
        other => other.to_json(),
    }
}

pub(crate) fn session_key(worker: &str, root: &Path) -> String {
    if worker.trim().is_empty() {
        format!(
            "project-{}",
            crate::util::fnv1a(&root.display().to_string())
        )
    } else {
        worker.to_string()
    }
}

/// Arguments that tell `mx mcp` which worker it belongs to. A blank worker
/// means the entry was installed outside a worker: there is no identity to
/// report, so `--self` is omitted rather than passed empty.
fn identity_args(root: &Path, worker: &str, parent: &str, socket: &str) -> Vec<String> {
    let mut args = vec![
        "mcp".to_string(),
        "--root".to_string(),
        root.display().to_string(),
    ];
    if !socket.trim().is_empty() {
        args.push("--socket".to_string());
        args.push(socket.to_string());
    }
    if !worker.trim().is_empty() {
        args.push("--self".to_string());
        args.push(worker.to_string());
    }
    if !parent.trim().is_empty() {
        args.push("--parent".to_string());
        args.push(parent.to_string());
    }
    args
}

/// The per-worker Claude Code MCP file. `--strict-mcp-config` limits the
/// session to this server, so each worker gets its own identity instead of
/// inheriting whichever project `.mcp.json` happens to be checked in.
pub(crate) fn claude_mcp_json(
    mx: &str,
    root: &Path,
    worker: &str,
    parent: &str,
    socket: &str,
) -> String {
    let args = identity_args(root, worker, parent, socket);
    merge_mcp_servers_json("", mx, &args, root, Some(TOOL_TIMEOUT_SEC * 1000))
        .expect("an empty document is always valid")
}

/// Merge the mx entry into a Claude Code style `mcpServers` document.
///
/// Existing servers are preserved: a project may already declare others, and
/// `--strict-mcp-config` only limits which files are read, not their contents.
pub(crate) fn merge_mcp_servers_json(
    existing: &str,
    mx: &str,
    args: &[String],
    root: &Path,
    timeout_ms: Option<u64>,
) -> Result<String, String> {
    let mut value = if existing.trim().is_empty() {
        Json::Object(Vec::new())
    } else {
        // The parser names the offending character, and the file is the
        // user's: sanitize before the message reaches the terminal.
        Json::parse(existing).map_err(|e| display_safe(&e, false))?
    };
    let Json::Object(ref mut top) = value else {
        return Err(".mcp.json must contain a JSON object".to_string());
    };
    let servers = match top.iter().position(|(k, _)| k == "mcpServers") {
        Some(i) => match &mut top[i].1 {
            Json::Object(items) => items,
            _ => return Err("the mcpServers setting must be a JSON object".to_string()),
        },
        None => {
            top.push(("mcpServers".to_string(), Json::Object(Vec::new())));
            match &mut top.last_mut().unwrap().1 {
                Json::Object(items) => items,
                _ => unreachable!(),
            }
        }
    };
    let mut fields = vec![
        ("type".to_string(), Json::String("stdio".into())),
        ("command".to_string(), Json::String(mx.to_string())),
        (
            "args".to_string(),
            Json::Array(args.iter().map(|a| Json::String(a.clone())).collect()),
        ),
        ("cwd".to_string(), Json::String(root.display().to_string())),
    ];
    if let Some(ms) = timeout_ms {
        fields.push(("timeout".to_string(), Json::Number(ms.to_string())));
    }
    let entry = Json::Object(fields);
    match servers.iter().position(|(k, _)| k == "mx") {
        Some(i) => servers[i].1 = entry,
        None => servers.push(("mx".to_string(), entry)),
    }
    let mut body = value.to_json_pretty();
    body.push('\n');
    Ok(body)
}

/// Prime's user-level settings file: `$PRIME_AGENT_CODING_AGENT_DIR/settings.json`,
/// else `$PI_CODING_AGENT_DIR/settings.json`, else `~/.prime/agent/settings.json`.
pub(crate) fn prime_settings_path() -> Result<PathBuf, String> {
    let agent_dir = prime_agent_dir_from(
        std::env::var_os("PRIME_AGENT_CODING_AGENT_DIR"),
        std::env::var_os("PI_CODING_AGENT_DIR"),
        crate::util::home_dir(),
    )
    .ok_or("cannot locate PRIME_AGENT_CODING_AGENT_DIR or HOME")?;
    Ok(agent_dir.join("settings.json"))
}

/// Pure half of [`prime_settings_path`], so the fallback order is testable
/// without mutating the process environment.
fn prime_agent_dir_from(
    prime_dir: Option<std::ffi::OsString>,
    pi_dir: Option<std::ffi::OsString>,
    home: Option<PathBuf>,
) -> Option<PathBuf> {
    prime_dir
        .filter(|v| !v.is_empty())
        .or_else(|| pi_dir.filter(|v| !v.is_empty()))
        .map(PathBuf::from)
        .or_else(|| home.map(|h| h.join(".prime").join("agent")))
}

/// Merge the mx server into Prime Agent's user-level settings.
///
/// The model reaches the tools through `await mcp.call_tool("mx", ...)`.
/// Prime passes only a short allowlist of environment variables to a stdio
/// child, so the worker identity and its project arrive through `env`
/// references (`{"MX_AGENT": {"env": "MX_AGENT"}}`): Prime copies each
/// referenced variable from its own environment, which is the worker's. The
/// entry is global because Prime ignores project-scoped `mcpServers`, so it
/// must not pin `--root` or `cwd`: a pinned root sent a worker's siblings in
/// another project to the wrong registry.
pub(crate) fn merge_prime_settings(existing: &str, mx: &str) -> Result<String, String> {
    let mut value = if existing.trim().is_empty() {
        Json::Object(Vec::new())
    } else {
        Json::parse(existing).map_err(|e| display_safe(&e, false))?
    };
    let Json::Object(ref mut top) = value else {
        return Err("settings.json must contain a JSON object".to_string());
    };
    let index = top.iter().position(|(k, _)| k == "mcpServers");
    let servers = match index {
        Some(i) => match &mut top[i].1 {
            Json::Object(items) => items,
            Json::Null => {
                top[i].1 = Json::Object(Vec::new());
                match &mut top[i].1 {
                    Json::Object(items) => items,
                    _ => unreachable!(),
                }
            }
            _ => return Err("the mcpServers setting must be a JSON object".to_string()),
        },
        None => {
            top.push(("mcpServers".to_string(), Json::Object(Vec::new())));
            match &mut top.last_mut().unwrap().1 {
                Json::Object(items) => items,
                _ => unreachable!(),
            }
        }
    };
    let entry = Json::Object(vec![
        ("type".into(), Json::String("stdio".into())),
        ("command".into(), Json::String(mx.to_string())),
        // No `--root`/`cwd`: this is a user-level file shared by every project.
        // MX_PROJECT is copied from the worker's own environment, so an
        // mx-spawned worker resolves its project; a standalone Prime falls back
        // to the process working directory.
        ("args".into(), Json::Array(vec![Json::String("mcp".into())])),
        (
            "env".into(),
            Json::Object(vec![
                (
                    "MX_AGENT".into(),
                    Json::Object(vec![("env".into(), Json::String("MX_AGENT".into()))]),
                ),
                (
                    "MX_PARENT".into(),
                    Json::Object(vec![("env".into(), Json::String("MX_PARENT".into()))]),
                ),
                (
                    "MX_PROJECT".into(),
                    Json::Object(vec![("env".into(), Json::String("MX_PROJECT".into()))]),
                ),
                // Prime forwards only a short allowlist to stdio children.
                // Without this, a worker on a non-default socket would send
                // list/capture/spawn to the default tmux server.
                (
                    "MX_TMUX_SOCKET".into(),
                    Json::Object(vec![("env".into(), Json::String("MX_TMUX_SOCKET".into()))]),
                ),
            ]),
        ),
        (
            "callTimeoutMs".into(),
            Json::Number((TOOL_TIMEOUT_SEC * 1000).to_string()),
        ),
    ]);
    match servers.iter().position(|(k, _)| k == "mx") {
        Some(i) => servers[i].1 = entry,
        None => servers.push(("mx".to_string(), entry)),
    }
    let mut body = value.to_json_pretty();
    body.push('\n');
    Ok(body)
}

pub(crate) fn toml_string(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// Write the integration into the harness's own configuration, so `mx` is
/// available there without launching through mx.
///
/// Claude gets a project `.mcp.json`, Codex an entry in CODEX_HOME/config.toml,
/// Prime its user-level `settings.json`, Pi a project extension and OMP the
/// extension under its project extension directory. All are idempotent; the
/// per-worker launch wiring stays authoritative.
pub fn install_into_harness(root: &Path, harness: &str) -> Result<Vec<PathBuf>, String> {
    let kind = crate::harness::HarnessKind::from_name(harness);
    kind.driver().install(harness, root)
}

/// The shared tail of every `install_for` arm: append the project
/// instructions file (`AGENTS.md`, or `CLAUDE.md` for Claude Code) to the
/// files a driver already produced and wrap the list for return. Each arm
/// supplies only its own files and the instructions file name.
fn install_result(
    root: &Path,
    mut files: Vec<PathBuf>,
    instructions: &str,
) -> Result<Vec<PathBuf>, String> {
    files.push(write_instructions(root, instructions)?);
    Ok(files)
}

/// The per-kind body the harness drivers call: `name` is the configured name so
/// an alias keeps its own spelling in messages, `kind` selects the integration.
pub(crate) fn install_for_kind(
    root: &Path,
    name: &str,
    kind: crate::harness::HarnessKind,
) -> Result<Vec<PathBuf>, String> {
    match kind.as_str() {
        "claude" => {
            let file = root.join(".mcp.json");
            let mx = mx_binary().display().to_string();
            // Project file: sidecar lock guards the read-merge-write.
            let _lock = lock_config(&file, false)?;
            let existing = read_or_empty(&file)?;
            let body = merge_mcp_servers_json(
                &existing,
                &mx,
                &[
                    "mcp".to_string(),
                    "--root".to_string(),
                    root.display().to_string(),
                ],
                root,
                None,
            )
            .map_err(|e| {
            format!(
                "cannot update {}: {}",
                display_safe(&file.display().to_string(), false),
                display_safe(&e.to_string(), false)
            )
        })?;
            atomic_write(&file, &body)
                .map_err(|e| format!(
            "cannot write {}: {}",
            display_safe(&file.display().to_string(), false),
            display_safe(&e.to_string(), false)
        ))?;
            // Claude Code reads CLAUDE.md as its project memory file.
            install_result(root, vec![file], "CLAUDE.md")
        }
        "prime" => {
            // Prime ignores project-scoped `mcpServers`, so the persistent
            // install has to land in the same user-level file the per-worker
            // launch uses.
            let file = prime_settings_path()?;
            crate::util::ensure_dir(file.parent().unwrap()).map_err(|e| {
                format!(
                    "cannot create {}: {}",
                    display_safe(&file.parent().unwrap().display().to_string(), false),
                    display_safe(&e.to_string(), false)
                )
            })?;
            // User-level file shared across projects: global lock.
            let _lock = lock_config(&file, true)?;
            let existing = read_or_empty(&file)?;
            let mx = mx_binary().display().to_string();
            let body = merge_prime_settings(&existing, &mx)?;
            atomic_write(&file, &body)
                .map_err(|e| format!(
            "cannot write {}: {}",
            display_safe(&file.display().to_string(), false),
            display_safe(&e.to_string(), false)
        ))?;
            install_result(root, vec![file], "AGENTS.md")
        }
        "codex" => {
            let home = codex_home()?;
            let config = home.join("config.toml");
            let mx = mx_binary().display().to_string();
            let block = format!(
                // `approve` is inert under an `approval_policy = "never"`
                // worker; it still guards a globally installed server running
                // with an interactive policy.
                // No `--root`: this file is the *global* Codex config, so a
                // pinned root sent every Codex session on the machine — in any
                // project — to the registry of the directory where mx install
                // first ran. Codex gives the stdio child its own working
                // directory, and `mx mcp` then walks up to the nearest project.
                "\n[mcp_servers.mx]\ncommand = {}\nargs = [\"mcp\"]\nstartup_timeout_sec = 10\ntool_timeout_sec = {}\nenabled_tools = {}\ndefault_tools_approval_mode = \"approve\"\n",
                toml_string(&mx),
                TOOL_TIMEOUT_SEC,
                enabled_tools_toml(&crate::policy::ToolPolicy::all()),
            );
            // Global Codex config shared by every session: global lock.
            let _lock = lock_config(&config, true)?;
            let existing = read_or_empty(&config)?;
            // `developer_instructions` is a ROOT key: it must appear before the
            // first [table], otherwise TOML binds it to that table and Codex
            // ignores it as mcp_servers.mx.developer_instructions.
            let body = rewrite_codex_config(&existing, &block, &prompt_note());
            atomic_write(&config, &body)
                .map_err(|e| {
                format!(
                    "cannot write {}: {}",
                    display_safe(&config.display().to_string(), false),
                    display_safe(&e.to_string(), false)
                )
            })?;
            install_result(root, vec![config], "AGENTS.md")
        }
        "omp" => {
            let dir = root.join(".omp").join("extensions");
            crate::util::ensure_dir(&dir)
                .map_err(|e| {
        format!(
            "cannot create {}: {}",
            display_safe(&dir.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })?;
            let file = dir.join("mx-omp.ts");
            // The tracked copy keeps the sentinel, never this machine's binary path:
            // a repository-tracked file must not bake an absolute path, and the template
            // resolves `mx` on PATH. This is the same body a spawn writes (see omp_setup).
            atomic_write(&file, &omp_extension_tracked_body())
            .map_err(|e| format!(
            "cannot write {}: {}",
            display_safe(&file.display().to_string(), false),
            display_safe(&e.to_string(), false)
        ))?;
            install_result(root, vec![file], "AGENTS.md")
        }
        "pi" => {
            // `mx install pi` is the persistent counterpart of the per-worker
            // wiring: the project MCP file is discovered by `pi mcp list`, and
            // `.pi/extensions` makes the tools available to any Pi started in
            // the project, including one launched outside mx.
            let dir = root.join(".pi").join("extensions");
            crate::util::ensure_dir(&dir)
                .map_err(|e| {
        format!(
            "cannot create {}: {}",
            display_safe(&dir.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })?;
            let file = dir.join("mx-pi.ts");
            write_pi_extension(&file, &mx_binary().display().to_string())?;
            let mcp_file = write_pi_mcp_config(root, &mx_binary().display().to_string())?;
            install_result(root, vec![file, mcp_file], "AGENTS.md")
        }
        "freepi" => {
            // free-pi refuses `-e`, so there is no extension to install. The
            // project MCP file is the whole wiring, plus the trust entry
            // without which free-pi ignores that file after asking.
            let mcp_file = write_pi_mcp_config(root, &mx_binary().display().to_string())?;
            let trust = trust_freepi_project(root)?;
            install_result(root, vec![mcp_file, trust], "AGENTS.md")
        }
        "freebuff" => {
            // Freebuff warns about untrusted `.agents` files; users run
            // `mx install freebuff` on purpose, so trust the checkout and write
            // the server list it loads from `.agents/mcp.json`.
            let mcp_file = write_freebuff_mcp_config(root, &mx_binary().display().to_string())?;
            install_result(root, vec![mcp_file], "AGENTS.md")
        }
        "fx" => {
            // fx has no approved project server file; the user-level
            // `~/.fx/mcp.json` is what a plain `fx` session loads without a
            // prompt.
            let mx = mx_binary().display().to_string();
            let entry = fx_mcp_entry(&mx);
            let mcp_file = merge_mcp_server(&fx_mcp_path()?, true, entry)?;
            install_result(root, vec![mcp_file], "AGENTS.md")
        }
        "jcode" => {
            let mx = mx_binary().display().to_string();
            let entry = jcode_mcp_entry(&mx);
            let mcp_file = merge_mcp_server(&root.join(".jcode").join("mcp.json"), false, entry)?;
            install_result(root, vec![mcp_file], "AGENTS.md")
        }
        "opencode" => {
            // OpenCode has no CLI flag that injects an MCP server for one
            // launch: the server list is read from `opencode.json`, so the
            // install writes the project file a plain `opencode` session loads.
            // Same document the per-worker wiring writes, minus the worker.
            let file = root.join("opencode.json");
            write_opencode_config(&file, &mx_binary().display().to_string(), root, root)?;
            // OpenCode has no system-prompt flag and no extension API, so the
            // brief reaches the model through the project context file.
            install_result(root, vec![file], "AGENTS.md")
        }
        "unharnessed" => {
            // Unharnessed reads project servers from `.unharnessed/settings.json`,
            // walking up from its start directory. The install writes that file
            // with no baked identity: a standalone session has no worker, and
            // `mx mcp` walks up to the nearest project on its own.
            let file = root.join(".unharnessed").join("settings.json");
            let mx = mx_binary().display().to_string();
            let args = vec!["mcp".to_string(), "--root".to_string(), root.display().to_string()];
            let entry = unharnessed_mcp_entry(&mx, &args);
            let path = merge_mcp_server(&file, false, entry)?;
            // Unharnessed discovers AGENTS.md, which carries the brief.
            install_result(root, vec![path], "AGENTS.md")
        }
        _ => Err(format!(
            "`mx install {}` is not supported yet (claude, codex, prime, pi, omp, freepi, freebuff, fx, jcode, opencode and unharnessed only)",
            crate::util::display_safe(&name.to_ascii_lowercase(), false)
        )),
    }
}

/// The plugin-aware entry `mx install` uses: a `tool` or `harness` plugin
/// named after the harness with an `install` hook runs it instead of the
/// built-in wiring. Any other kind is ignored, the way [`setup_for`] ignores
/// it: a panel or a `cli` plugin has no business rewiring a harness.
pub fn install_for(root: &Path, cfg: &Config, harness: &str) -> Result<Vec<PathBuf>, String> {
    let plugin = cfg.plugins.get(harness).filter(|p| {
        p.enabled
            && matches!(
                p.kind,
                crate::plugin::Kind::Tool | crate::plugin::Kind::Harness
            )
            && p.hooks.install.is_some()
    });
    if let Some(plugin) = plugin {
        let argv = plugin.hooks.install.as_ref().expect("filtered above");
        // Inherit stdio so the user sees the hook's output, bounded by the 5 s
        // timeout so a wedged install hook cannot hang `mx install`.
        crate::worker::run_hook_inherit(argv, root).map_err(|e| {
            format!(
                "install hook `{}`: {}",
                display_safe(&argv[0], false),
                e
            )
        })?;
        return Ok(vec![]);
    }
    install_into_harness(root, harness)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(tag: &str) -> crate::util::TempRoot {
        crate::util::TempRoot::new(tag)
    }

    #[test]
    fn fx_entry_references_the_worker_environment_and_keeps_other_servers() {
        // fx strips an MCP child's environment down to HOME/PATH/PWD/TERM/USER
        // and expands `${VAR}` in env values from its own environment, so the
        // entry must pass the mx identity that way.
        let entry = fx_mcp_entry("/opt/mx");
        let fields = entry.as_object().unwrap();
        let env = fields
            .iter()
            .find(|(k, _)| k == "env")
            .and_then(|(_, v)| v.as_object())
            .unwrap();
        let value = |name: &str| {
            env.iter()
                .find(|(k, _)| k == name)
                .and_then(|(_, v)| v.as_str())
                .map(str::to_string)
                .unwrap()
        };
        assert_eq!(value("MX_AGENT"), "${MX_AGENT:-}");
        assert_eq!(value("MX_PARENT"), "${MX_PARENT:-}");
        assert_eq!(value("MX_PROJECT"), "${MX_PROJECT:-}");
        assert_eq!(value("MX_TMUX_SOCKET"), "${MX_TMUX_SOCKET:-}");

        // The user-level file is shared with servers mx does not own.
        let root = temp_root("mcppfx");
        let path = root.path().join("mcp.json");
        std::fs::write(
            &path,
            r#"{"mcpServers":{"other":{"command":"/bin/true"}},"keep":1}"#,
        )
        .unwrap();
        merge_mcp_server(&path, true, entry).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let parsed = Json::parse(&text).unwrap();
        let top = parsed.as_object().unwrap();
        assert!(top
            .iter()
            .any(|(k, v)| k == "keep" && v.as_u64() == Some(1)));
        let servers = top
            .iter()
            .find(|(k, _)| k == "mcpServers")
            .and_then(|(_, v)| v.as_object())
            .unwrap();
        assert!(servers.iter().any(|(k, _)| k == "other"), "{text}");
        let mx = servers
            .iter()
            .find(|(k, _)| k == "mx")
            .map(|(_, v)| v)
            .unwrap();
        assert_eq!(
            mx.as_object()
                .unwrap()
                .iter()
                .find(|(k, _)| k == "command")
                .and_then(|(_, v)| v.as_str()),
            Some("/opt/mx")
        );
    }

    #[test]
    fn jcode_setup_writes_the_project_file_and_leaves_identity_to_env() {
        let root = temp_root("mcppjc");
        let setup = setup_in(
            &root,
            "jcode",
            "reviewer",
            "parent",
            &root,
            "",
            &crate::policy::ToolPolicy::all(),
        )
        .unwrap();
        // jcode takes no positional prompt: the launch supplies no MCP args and
        // the task is typed into the TUI.
        assert!(setup.args.is_empty(), "{:?}", setup.args);
        assert_eq!(setup.files, vec![root.join(".jcode/mcp.json")]);
        let text = std::fs::read_to_string(&setup.files[0]).unwrap();
        let parsed = Json::parse(&text).unwrap();
        let servers = parsed
            .as_object()
            .and_then(|o| o.iter().find(|(k, _)| k == "mcpServers"))
            .and_then(|(_, v)| v.as_object())
            .unwrap();
        let mx = servers
            .iter()
            .find(|(k, _)| k == "mx")
            .and_then(|(_, v)| v.as_object())
            .unwrap();
        let args = mx
            .iter()
            .find(|(k, _)| k == "args")
            .and_then(|(_, v)| v.as_array_strings())
            .unwrap();
        // jcode forwards its environment to the stdio child, so no --self
        // argument can go stale when a sibling overwrites a shared file.
        assert_eq!(args, vec!["mcp".to_string()]);
        let env = mx
            .iter()
            .find(|(k, _)| k == "env")
            .and_then(|(_, v)| v.as_object())
            .unwrap();
        assert!(env.is_empty(), "{text}");
    }

    #[test]
    fn opencode_setup_writes_mcp_servers_with_environment_identity() {
        let root = temp_root("mcppoc");
        let setup = setup_in(
            &root,
            "opencode",
            "reviewer",
            "parent",
            &root,
            "",
            &crate::policy::ToolPolicy::all(),
        )
        .unwrap();
        // No argv flag can add a server, and the file is the one OpenCode
        // loads with the highest precedence inside the project.
        assert!(setup.args.is_empty(), "{:?}", setup.args);
        assert_eq!(setup.files.len(), 1, "{:?}", setup.files);
        assert_eq!(setup.files[0], root.join(".opencode").join("opencode.json"));
        let text = std::fs::read_to_string(&setup.files[0]).unwrap();
        let parsed = Json::parse(&text).unwrap();
        let mx = parsed
            .as_object()
            .and_then(|o| o.iter().find(|(k, _)| k == "mcp"))
            .and_then(|(_, v)| v.as_object())
            .and_then(|o| o.iter().find(|(k, _)| k == "servers"))
            .and_then(|(_, v)| v.as_object())
            .and_then(|o| o.iter().find(|(k, _)| k == "mx"))
            .and_then(|(_, v)| v.as_object())
            .unwrap();
        let field = |name: &str| mx.iter().find(|(k, _)| k == name).map(|(_, v)| v).unwrap();
        // OpenCode 2 requires the type and an argv array, not a command string.
        assert_eq!(field("type").as_str(), Some("local"));
        let command = field("command").as_array_strings().unwrap();
        assert_eq!(command[1], "mcp");
        assert!(command.contains(&"--root".to_string()), "{command:?}");
        // Identity must not be baked into the shared command line.
        assert!(!command.iter().any(|a| a == "--self"), "{command:?}");
        let env = field("environment").as_object().unwrap();
        let value = |name: &str| {
            env.iter()
                .find(|(k, _)| k == name)
                .and_then(|(_, v)| v.as_str())
                .unwrap()
        };
        assert_eq!(value("MX_AGENT"), "{env:MX_AGENT}");
        assert_eq!(value("MX_PARENT"), "{env:MX_PARENT}");
        assert_eq!(value("MX_PROJECT"), "{env:MX_PROJECT}");
        assert_eq!(value("MX_TMUX_SOCKET"), "{env:MX_TMUX_SOCKET}");
        // `wait_workers` blocks for up to 120 s server-side.
        assert_eq!(field("timeout").as_u64(), Some(TOOL_TIMEOUT_SEC * 1000));
        assert_eq!(field("codemode").as_bool(), Some(false));

        // A second worker rewrites the same file with the same entry: identity
        // is in the environment, so nothing per-worker can go stale here.
        let other = setup_in(
            &root,
            "opencode",
            "tester",
            "parent",
            &root,
            "",
            &crate::policy::ToolPolicy::all(),
        )
        .unwrap();
        assert_eq!(setup.files[0], other.files[0]);
        let text = std::fs::read_to_string(&setup.files[0]).unwrap();
        assert_eq!(text.matches("\"mx\"").count(), 1, "{text}");
        assert!(!root.join("opencode.json").exists());
    }

    #[test]
    fn claude_gets_a_per_worker_config_and_strict_tools() {
        let root = temp_root("mcpc");
        let setup = setup_in(
            &root,
            "claude",
            "reviewer",
            "parent",
            &root,
            "",
            &crate::policy::ToolPolicy::all(),
        )
        .unwrap();
        let joined = setup.args.join(" ");
        // Without --strict-mcp-config a project .mcp.json approval prompt can
        // stall a fresh worker before its first turn.
        assert!(joined.contains("--strict-mcp-config"), "{joined}");
        assert!(joined.contains("--mcp-config="), "{joined}");
        assert!(joined.contains("mcp__mx__*"), "{joined}");
        let file = &setup.files[0];
        let text = std::fs::read_to_string(file).unwrap();
        let parsed = Json::parse(&text).unwrap();
        let servers = parsed
            .as_object()
            .and_then(|o| o.iter().find(|(k, _)| k == "mcpServers"))
            .and_then(|(_, v)| v.as_object())
            .unwrap();
        let mx = servers
            .iter()
            .find(|(k, _)| k == "mx")
            .map(|(_, v)| v)
            .expect("mx server missing");
        let mx = mx.as_object().unwrap();
        assert_eq!(mx[0].0, "type");
        assert_eq!(mx[0].1.as_str(), Some("stdio"));
        let args = mx
            .iter()
            .find(|(k, _)| k == "args")
            .and_then(|(_, v)| v.as_array_strings())
            .unwrap();
        assert!(args.contains(&"--self".to_string()), "{args:?}");
        assert!(args.contains(&"reviewer".to_string()), "{args:?}");
        assert!(args.contains(&"parent".to_string()), "{args:?}");
        assert!(
            mx.iter()
                .any(|(k, v)| k == "timeout" && v.as_u64() == Some(TOOL_TIMEOUT_SEC * 1000)),
            "{text}"
        );
    }

    #[test]
    fn prime_merges_settings_without_losing_user_values() {
        let text = merge_prime_settings(
            r#"{"defaultProvider":"groq","compaction":{"thresholdPercent":0.75},"mcpServers":{"other":{"type":"stdio","command":"/bin/true","args":[]}}}"#,
            "/opt/mx",
        )
        .unwrap();
        // Pretty output must stay valid JSON, including the preserved float.
        assert!(Json::parse(&text).is_ok(), "{text}");
        assert!(text.contains("\"defaultProvider\": \"groq\""), "{text}");
        // Floats must round-trip exactly; the number parser once truncated them.
        assert!(text.contains("0.75"), "{text}");
        assert!(text.contains("\"other\""), "{text}");
        assert!(text.contains("\"mx\""), "{text}");
        // The user-level entry must stay project-agnostic: a pinned root sent
        // every Prime worker on the machine to one project's registry.
        assert!(!text.contains("--root"), "{text}");
        assert!(!text.contains("\"cwd\""), "{text}");
        // Prime only forwards a short allowlist to stdio children, so identity
        // and the project travel as env references resolved from the worker's
        // own environment.
        let parsed = Json::parse(&text).unwrap();
        let servers = parsed
            .as_object()
            .and_then(|o| o.iter().find(|(k, _)| k == "mcpServers"))
            .and_then(|(_, v)| v.as_object())
            .unwrap();
        assert_eq!(servers.iter().filter(|(k, _)| k == "mx").count(), 1);
        let mx = servers
            .iter()
            .find(|(k, _)| k == "mx")
            .and_then(|(_, v)| v.as_object())
            .unwrap();
        let env = mx
            .iter()
            .find(|(k, _)| k == "env")
            .and_then(|(_, v)| v.as_object())
            .unwrap();
        for name in ["MX_AGENT", "MX_PARENT", "MX_PROJECT", "MX_TMUX_SOCKET"] {
            let reference = env
                .iter()
                .find(|(k, _)| k == name)
                .and_then(|(_, v)| v.as_object())
                .unwrap_or_else(|| panic!("{name} missing from {text}"));
            assert_eq!(reference.len(), 1, "{text}");
            assert_eq!(reference[0].0, "env", "{text}");
            assert_eq!(reference[0].1.as_str(), Some(name), "{text}");
        }
    }

    #[test]
    fn prime_reads_the_agent_dir_override_not_the_project() {
        // Prime nulls `mcpServers` in project settings, so the integration must
        // target the user-level agent directory.
        assert_eq!(
            prime_agent_dir_from(
                Some("/tmp/prime-agent".into()),
                Some("/tmp/pi-agent".into()),
                Some("/home/someone".into()),
            ),
            Some(PathBuf::from("/tmp/prime-agent"))
        );
        assert_eq!(
            prime_agent_dir_from(None, Some("/tmp/pi-agent".into()), None),
            Some(PathBuf::from("/tmp/pi-agent"))
        );
        assert_eq!(
            prime_agent_dir_from(None, None, Some("/home/someone".into())),
            Some(PathBuf::from("/home/someone").join(".prime").join("agent"))
        );
    }

    #[test]
    fn install_claude_writes_a_project_mcp_json() {
        let root = temp_root("mcpci");
        std::fs::write(
            root.join(".mcp.json"),
            r#"{"mcpServers":{"keep":{"type":"http","url":"https://example.com/mcp"}}}"#,
        )
        .unwrap();
        install_into_harness(&root, "claude").unwrap();
        let text = std::fs::read_to_string(root.join(".mcp.json")).unwrap();
        assert!(text.contains("\"keep\""), "{text}");
        assert!(text.contains("\"mx\""), "{text}");
        assert!(root.join("CLAUDE.md").exists());
    }

    #[test]
    fn prime_setup_accepts_an_empty_mcp_servers_table() {
        let text = merge_prime_settings(r#"{"mcpServers":{}}"#, "/opt/mx").unwrap();
        assert!(text.contains("\"mx\""), "{text}");
        // No pinned root or cwd: the entry is global and project-agnostic.
        assert!(!text.contains("--root"), "{text}");
        assert!(!text.contains("\"cwd\""), "{text}");
    }

    #[test]
    fn omp_setup_loads_native_extension_without_blocking_tools() {
        let root = crate::util::TempRoot::new("mcpo");
        std::fs::create_dir_all(&root).unwrap();
        let setup = setup_in(
            &root,
            "omp",
            "",
            "",
            &root,
            "",
            &crate::policy::ToolPolicy::all(),
        )
        .unwrap();
        // The extension is loaded explicitly and no built-in tool is excluded.
        assert_eq!(setup.args.first().map(String::as_str), Some("-e"));
        assert!(!setup.args.iter().any(|a| a == "--exclude-tools"));
        assert!(!setup.args.iter().any(|a| a == "--tools"));
        let text = std::fs::read_to_string(&setup.files[0]).unwrap();
        assert!(text.contains("registerTool"));
        assert!(text.contains("spawn_worker"));
    }

    /// A copy that kept the rule sentinel advertised the fallback description
    /// while carrying a current-looking header whenever the hash covered only
    /// the template. The header alone must never be enough.
    #[test]
    fn a_sentinel_bearing_extension_is_never_current() {
        let injected = format!("{}\n{}", extension_fingerprint(), omp_extension_rule_body());
        assert!(
            !injected.contains(OMP_RULE_DECLARATION),
            "the injected body must not keep the declaration sentinel"
        );
        assert!(omp_extension_is_current(&injected));
        // Same header, rule never injected: what a template-only hash accepted.
        let sentinel = format!(
            "{}\n{}",
            extension_fingerprint(),
            include_str!("../tools/mx-omp.ts")
        );
        assert!(
            !omp_extension_is_current(&sentinel),
            "a body that kept {OMP_RULE_DECLARATION} must be refreshed"
        );
        assert!(!omp_extension_is_current("// generated by an older mx\n"));
        // `replacen(..., 1)` fills the FIRST occurrence. If the guard ever moved
        // above the declaration the guard would be filled instead, leaving
        // `capabilityRule` as the literal sentinel and the extension dead on
        // startup — and every assertion above would still pass.
        let template = include_str!("../tools/mx-omp.ts");
        let declaration = template
            .find(OMP_RULE_DECLARATION)
            .expect("declaration gone");
        let guard = template
            .find("=== \"__MX_CAPABILITY_RULE__\"")
            .expect("guard gone");
        assert!(
            declaration < guard,
            "the rule declaration must come first: the guard now shadows the sentinel"
        );
        // And the generated body really lost it.
        let body = omp_extension_body("mx");
        assert!(
            !body.contains(OMP_RULE_DECLARATION),
            "the generated extension still carries the rule sentinel"
        );
        assert_eq!(
            body.matches(&capability_rule_paragraph()).count(),
            1,
            "the canonical rule must appear exactly once in the generated extension"
        );
    }

    /// The committed copy is what the project's own OMP sessions load, so it
    /// has to carry the rule: a sentinel there means every model reading the
    /// `spawn_worker` description gets the fallback instead of the decision.
    #[test]
    fn the_committed_extension_carries_the_rule() {
        let tracked = include_str!("../.omp/extensions/mx-omp.ts");
        assert!(
            !tracked.contains(OMP_RULE_DECLARATION),
            "the committed extension kept the sentinel"
        );
        assert!(
            tracked.contains(&capability_rule_paragraph()),
            "the committed extension lacks the canonical rule"
        );
    }

    #[test]
    fn pi_setup_loads_extension_and_project_mcp_file() {
        let root = crate::util::TempRoot::new("mcppworker");
        std::fs::create_dir_all(&root).unwrap();
        let setup = setup_in(
            &root,
            "pi",
            "child",
            "parent",
            &root,
            "",
            &crate::policy::ToolPolicy::all(),
        )
        .unwrap();
        assert_eq!(setup.args.first().map(String::as_str), Some("-e"));
        assert_eq!(setup.files.len(), 2);
        let ext = std::fs::read_to_string(&setup.files[0]).unwrap();
        assert!(ext.contains("registerMcpServer"));
        assert!(ext.contains("MX_AGENT"));
        let mcp = std::fs::read_to_string(&setup.files[1]).unwrap();
        let parsed = Json::parse(&mcp).unwrap();
        let servers = parsed
            .as_object()
            .and_then(|o| o.iter().find(|(k, _)| k == "mcpServers"))
            .map(|(_, v)| v)
            .and_then(Json::as_object)
            .unwrap();
        let entry = servers
            .iter()
            .find(|(k, _)| k == "mx")
            .map(|(_, v)| v)
            .and_then(Json::as_object)
            .unwrap();
        let get = |key: &str| {
            entry
                .iter()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.clone())
                .unwrap()
        };
        assert_eq!(get("exposure").as_str(), Some("direct"));
        assert_eq!(get("timeout").as_u64(), Some(TOOL_TIMEOUT_SEC));
        let args = get("args").as_array_strings().unwrap();
        assert_eq!(args[0], "mcp");
        assert!(args.iter().any(|a| a == "--root"));
        // Identity stays implicit: Pi expands ${VAR} in env values, not args.
        assert!(!args.iter().any(|a| a.contains("${")), "{args:?}");
    }

    #[test]
    fn freepi_setup_uses_the_pi_project_file_without_an_extension() {
        // free-pi's own parser exits on `-e`, so the launch must add no
        // arguments at all; the project MCP file is the whole wiring.
        let root = crate::util::TempRoot::new("mcppfreepi");
        std::fs::create_dir_all(&root).unwrap();
        let agent_dir = root.join("agent");
        let mcp = write_pi_mcp_config(&root, "/opt/mx").unwrap();
        let trust = trust_freepi_project_in(&agent_dir, &root).unwrap();
        assert_eq!(mcp, root.join(PI_MCP_FILE));
        assert_eq!(trust, agent_dir.join("trust.json"));
        let stored = std::fs::read_to_string(&trust).unwrap();
        let key = std::fs::canonicalize(&root).unwrap().display().to_string();
        assert!(stored.contains(&format!("\"{}\": true", key)), "{stored}");

        // A second spawn returns the same path and leaves the entry alone.
        let trust_again = trust_freepi_project_in(&agent_dir, &root).unwrap();
        assert_eq!(trust_again, trust);
        let stored_again = std::fs::read_to_string(&trust).unwrap();
        assert_eq!(stored, stored_again);
    }

    #[test]
    fn freepi_trust_keeps_other_projects_and_declined_entries() {
        let root = crate::util::TempRoot::new("mcpptrust");
        let agent_dir = root.join("agent");
        std::fs::create_dir_all(&agent_dir).unwrap();
        std::fs::write(
            agent_dir.join("trust.json"),
            "{\"/somewhere/else\": false, \"/third\": true}\n",
        )
        .unwrap();
        let project = root.join("project");
        std::fs::create_dir_all(&project).unwrap();
        let path = trust_freepi_project_in(&agent_dir, &project).unwrap();
        let parsed = Json::parse(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let entries = parsed.as_object().unwrap();
        assert!(entries
            .iter()
            .any(|(k, v)| k == "/third" && v.as_bool() == Some(true)));
        assert!(entries
            .iter()
            .any(|(k, v)| k == "/somewhere/else" && v.as_bool() == Some(false)));
        let added = std::fs::canonicalize(&project)
            .unwrap()
            .display()
            .to_string();
        assert!(entries
            .iter()
            .any(|(k, v)| k == &added && v.as_bool() == Some(true)));
    }

    #[test]
    fn freebuff_mcp_entry_matches_its_strict_schema() {
        let root = crate::util::TempRoot::new("mcppfb");
        std::fs::create_dir_all(&root).unwrap();
        let path = write_freebuff_mcp_config(&root, "/opt/mx").unwrap();
        assert_eq!(path, root.join(FREEBUFF_MCP_FILE));
        let parsed = Json::parse(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let servers = parsed
            .as_object()
            .and_then(|top| top.iter().find(|(k, _)| k == "mcpServers"))
            .and_then(|(_, v)| v.as_object())
            .unwrap();
        let mx = servers
            .iter()
            .find(|(k, _)| k == "mx")
            .and_then(|(_, v)| v.as_object())
            .unwrap();
        // freebuff's schema is a strict object: an unknown key is ignored at
        // best and an invalid file is skipped at worst, so it must hold exactly
        // type, command, args and env.
        let keys: Vec<&str> = mx.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, vec!["type", "command", "args", "env"]);
        assert_eq!(mx[0].1.as_str(), Some("stdio"));
        assert_eq!(mx[1].1.as_str(), Some("/opt/mx"));
        let args = mx[2].1.as_array_strings().unwrap();
        assert_eq!(args[0], "mcp");
        assert!(args.iter().any(|a| a == "--root"));
    }

    #[test]
    fn freebuff_mcp_config_keeps_other_servers() {
        let root = crate::util::TempRoot::new("mcppfbm");
        std::fs::create_dir_all(root.join(".agents")).unwrap();
        std::fs::write(
            root.join(FREEBUFF_MCP_FILE),
            r#"{"mcpServers":{"docs":{"type":"http","url":"https://example.com/mcp"}}}"#,
        )
        .unwrap();
        write_freebuff_mcp_config(&root, "/opt/mx").unwrap();
        let parsed =
            Json::parse(&std::fs::read_to_string(root.join(FREEBUFF_MCP_FILE)).unwrap()).unwrap();
        let servers = parsed
            .as_object()
            .and_then(|top| top.iter().find(|(k, _)| k == "mcpServers"))
            .and_then(|(_, v)| v.as_object())
            .unwrap();
        assert!(servers.iter().any(|(k, _)| k == "docs"));
        assert!(servers.iter().any(|(k, _)| k == "mx"));
    }

    #[test]
    fn pi_mcp_config_keeps_other_servers_and_top_level_keys() {
        let root = crate::util::TempRoot::new("mcpk");
        std::fs::create_dir_all(root.join(".pi")).unwrap();
        std::fs::write(
            root.join(PI_MCP_FILE),
            r#"{"mcpServers":{"docs":{"url":"https://example.com/mcp"}},"autoEnableCodemode":false}"#,
        )
        .unwrap();
        write_pi_mcp_config(&root, "/opt/mx").unwrap();
        write_pi_mcp_config(&root, "/opt/mx").unwrap();
        let text = std::fs::read_to_string(root.join(PI_MCP_FILE)).unwrap();
        let parsed = Json::parse(&text).unwrap();
        let top = parsed.as_object().unwrap();
        assert!(top
            .iter()
            .any(|(k, v)| k == "autoEnableCodemode" && v.as_bool() == Some(false)));
        let servers = top
            .iter()
            .find(|(k, _)| k == "mcpServers")
            .and_then(|(_, v)| v.as_object())
            .unwrap();
        assert!(servers.iter().any(|(k, _)| k == "docs"));
        assert_eq!(servers.iter().filter(|(k, _)| k == "mx").count(), 1);
        // Pretty output must stay valid JSON that Pi can read back.
        assert!(Json::parse(&text).is_ok());
    }

    #[test]
    fn codex_setup_inherits_worker_env() {
        let root = crate::util::TempRoot::new("mcpx");
        let setup = setup_in(
            &root,
            "codex",
            "",
            "",
            &root,
            "",
            &crate::policy::ToolPolicy::all(),
        )
        .unwrap();
        // Declaring `env` replaces the inherited environment, which drops
        // MX_AGENT and flattens the worker tree. Keep the table env-free.
        let joined = setup.args.join(" ");
        assert!(joined.contains("--no-daemon"), "{joined}");
        assert!(
            !joined.contains("env="),
            "the MCP server must inherit env: {joined}"
        );
        assert!(joined.contains("default_tools_approval_mode"), "{joined}");
    }

    #[test]
    fn codex_setup_passes_identity_timeout_and_shared_tools() {
        let root = crate::util::TempRoot::new("mcpid");
        let parented = setup_in(
            &root,
            "codex",
            "child",
            "parent",
            &root,
            "",
            &crate::policy::ToolPolicy::all(),
        )
        .unwrap();
        let joined = parented.args.join(" ");
        assert!(joined.contains("\"--self\",\"child\""), "{joined}");
        assert!(joined.contains("\"--parent\",\"parent\""), "{joined}");
        assert!(
            joined.contains(&format!("tool_timeout_sec={}", TOOL_TIMEOUT_SEC)),
            "{joined}"
        );
        for name in TOOL_NAMES
            .iter()
            .copied()
            .chain(std::iter::once(FEEDBACK_TOOL))
        {
            assert!(
                joined.contains(&format!("\"{}\"", name)),
                "{} missing: {joined}",
                name
            );
        }
        assert!(!joined.contains("back_to_orchestrator"), "{joined}");

        let unparented = setup_in(
            &root,
            "codex",
            "",
            "",
            &root,
            "",
            &crate::policy::ToolPolicy::all(),
        )
        .unwrap();
        let joined = unparented.args.join(" ");
        assert!(!joined.contains("--parent"), "{joined}");
        assert!(joined.contains("\"--self\",\"\""), "{joined}");
    }

    #[test]
    fn enabled_tools_block_matches_the_shared_list() {
        let block = enabled_tools_toml(&crate::policy::ToolPolicy::all());
        let expected = TOOL_NAMES
            .iter()
            .copied()
            .chain(std::iter::once(FEEDBACK_TOOL))
            .map(|name| format!("\"{}\"", name))
            .collect::<Vec<_>>()
            .join(",");
        assert_eq!(block, format!("[{}]", expected));
        assert!(!block.contains("back_to_orchestrator"));
    }

    #[test]
    fn enabled_tools_follows_a_restricted_policy() {
        let policy = crate::policy::ToolPolicy::parse("parent-only").unwrap();
        assert_eq!(
            enabled_tools_toml(&policy),
            "[\"message_parent\",\"report_feedback\"]"
        );
    }

    #[test]
    fn codex_profile_carries_the_project_trust_entry() {
        let home = crate::util::TempRoot::new("profhome");
        let root = crate::util::TempRoot::new("proj");
        let file = write_codex_profile_in(&home, &root, "reviewer", &root)
            .unwrap()
            .expect("a worker must get a profile");
        let body = std::fs::read_to_string(&file).unwrap();
        let project = root.path().display().to_string();
        assert_eq!(
            body,
            format!(
                "[projects.{}]\ntrust_level = \"trusted\"\n",
                toml_string(&project)
            )
        );
        // An install/preview call has no worker identity and writes nothing.
        assert!(write_codex_profile_in(&home, &root, "", &root)
            .unwrap()
            .is_none());
    }

    #[test]
    fn codex_setup_uses_the_profile_and_never_writes_it() {
        let root = crate::util::TempRoot::new("prof-setup");
        let setup = setup_in(
            &root,
            "codex",
            "child",
            "parent",
            &root,
            "",
            &crate::policy::ToolPolicy::all(),
        )
        .unwrap();
        let joined = setup.args.join(" ");
        assert!(joined.contains("--profile mx-child"), "{joined}");
        assert!(
            setup.files.is_empty(),
            "setup must not create CODEX_HOME files"
        );
    }

    #[test]
    fn instructions_name_every_advertised_tool() {
        assert_eq!(tool_names_missing_from_instructions(), Vec::<&str>::new());
        assert!(prompt_note().contains("wait_workers"));
    }

    fn brief_for(policy: &crate::policy::ToolPolicy) -> String {
        let vars = crate::config::Vars {
            name: "n",
            task: "t",
            dir: "/tmp",
            session: "mx-n",
            orchestrator: "main",
            parent: "",
            root: "/tmp",
            brief: "",
            mcp_args: &[],
            prime_session_file: "",
            prime_session_id: "",
            home: "",
            uid: "",
            runtime: "",
            objective: "",
            objective_text: "",
            model: "",
        };
        crate::config::brief(&vars, policy)
    }

    /// A restricted worker must not read an inventory it cannot call: the brief
    /// is rendered against the worker's own policy, because naming a tool every
    /// call refuses is what makes a model keep retrying a hidden one.
    #[test]
    fn the_brief_names_only_the_tools_the_worker_may_call() {
        let parent_only = brief_for(&crate::policy::ToolPolicy::parse("parent-only").unwrap());
        assert!(parent_only.contains("`message_parent("), "{parent_only}");
        assert!(parent_only.contains(FEEDBACK_TOOL), "{parent_only}");
        for hidden in crate::mcpconfig::TOOL_NAMES {
            if *hidden == "message_parent" {
                continue;
            }
            assert!(
                !parent_only.contains(hidden),
                "parent-only brief mentions {hidden}"
            );
        }
        // And it drops the CLI form the gate refuses.
        assert!(
            !parent_only.contains("mx worker spawn --name"),
            "{parent_only}"
        );
        // The unrestricted brief is the canonical one, unchanged.
        let all = brief_for(&crate::policy::ToolPolicy::all());
        for tool in crate::mcpconfig::TOOL_NAMES
            .iter()
            .copied()
            .chain(std::iter::once(FEEDBACK_TOOL))
        {
            assert!(all.contains(tool), "the unrestricted brief omits {tool}");
        }
        // An empty allowlist still renders the lead-in and the always-on tool,
        // never a colon with nothing after it.
        let none = brief_for(&crate::policy::ToolPolicy::from_names(Vec::<String>::new()));
        assert!(none.contains("like the harness's own tools:"), "{none}");
        assert!(none.contains(FEEDBACK_TOOL), "{none}");
        assert!(!none.contains("`spawn_worker("), "{none}");
    }

    /// Every advertised tool has a prompt entry, in the same order: a tool
    /// added to `TOOL_NAMES` without one would be callable and undocumented.
    #[test]
    fn every_tool_has_a_prompt_entry_in_order() {
        let names: Vec<&str> = TOOL_DOCS.iter().map(|(name, _)| *name).collect();
        assert_eq!(names, TOOL_NAMES.to_vec());
        for (name, doc) in TOOL_DOCS {
            assert!(doc.starts_with('`'), "{name} entry must open with its call");
            assert!(doc.contains(name), "{name} entry must name the tool");
        }
        assert!(
            !TOOL_DOCS.iter().any(|(name, _)| *name == FEEDBACK_TOOL),
            "report_feedback is rendered separately"
        );
    }

    /// Codex takes the note as a one-line `developer_instructions = "..."` TOML
    /// value and `toml_string` does not escape newlines, so a line break would
    /// write a config Codex refuses to parse.
    #[test]
    fn codex_note_stays_on_one_line() {
        let note = prompt_note();
        assert!(!note.contains('\n'), "{note}");
        assert!(!note.contains('\r'), "{note}");
    }

    /// The decision rule is the one thing every surface must state identically:
    /// the brief, the Codex note, the MCP `spawn_worker` description and the
    /// rule injected into the OMP extension. Wording them separately is what
    /// let them contradict each other.
    #[test]
    fn every_surface_states_the_same_rule() {
        // Lists keep their wrapping and bullet markers; single-line surfaces
        // flatten them. Compare the flattened form of each.
        fn flatten(text: &str) -> String {
            let mut out = String::new();
            for raw in text.lines() {
                let line = raw.trim();
                let line = line.strip_prefix("- ").unwrap_or(line);
                if line.is_empty() {
                    continue;
                }
                if !out.is_empty() {
                    out.push(' ');
                }
                out.push_str(line);
            }
            out
        }
        let rule = capability_rule_paragraph();
        let vars = crate::config::Vars {
            name: "n",
            task: "t",
            dir: "/tmp",
            session: "mx-n",
            orchestrator: "main",
            parent: "",
            root: "/tmp",
            brief: "",
            mcp_args: &[],
            prime_session_file: "",
            prime_session_id: "",
            home: "",
            uid: "",
            runtime: "",
            objective: "",
            objective_text: "",
            model: "",
        };
        for (surface, text) in [
            (
                "brief",
                crate::config::brief(&vars, &crate::policy::ToolPolicy::all()),
            ),
            ("codex note", prompt_note()),
            (
                "spawn_worker description",
                crate::mcp::spawn_worker_description(),
            ),
            ("omp extension", omp_extension_body("mx")),
            ("project block", instructions_body()),
        ] {
            assert!(
                flatten(&text).contains(&rule),
                "{surface} does not state the canonical rule"
            );
        }
        // And the parts are disjoint: the CLI form must not appear inside the
        // rule, or a single-line surface would carry shell syntax it cannot use.
        assert!(!rule.contains("mx worker spawn"), "{rule}");
        assert!(
            !rule.contains("mx worker --help"),
            "the rule must state the decision, not point at the help pages: {rule}"
        );
        // The retired wording said the opposite of the rule ("built-in subagents
        // remain available" without a criterion). `contains(&rule)` cannot
        // notice a surface that states both, so ban the old sentences outright.
        for (surface, text) in [
            (
                "brief",
                crate::config::brief(&vars, &crate::policy::ToolPolicy::all()),
            ),
            ("codex note", prompt_note()),
            (
                "spawn_worker description",
                crate::mcp::spawn_worker_description(),
            ),
            ("omp extension", omp_extension_body("mx")),
            ("project block", instructions_body()),
        ] {
            for retired in [
                "built-in subagents",
                "Built-in subagents",
                "still work normally",
                "Complements built-in subagents",
                "shares your context",
                "describe when to use one",
            ] {
                assert!(
                    !text.contains(retired),
                    "{surface} still carries the retired wording `{retired}`"
                );
            }
        }
    }

    /// The project's own copies are generated from this module. Without these
    /// guards a wording change updates the Rust source and silently leaves the
    /// committed `AGENTS.md` block and `.omp/extensions/mx-omp.ts` stating the
    /// old rule, which is exactly the drift this consolidation removes.
    #[test]
    fn tracked_generated_files_match_their_source() {
        let tracked = include_str!("../.omp/extensions/mx-omp.ts");
        // The tracked copy is generated WITH the rule and WITHOUT the binary
        // path: it must state the rule a model reads while deciding, and an
        // absolute path would make every spawn rewrite a tracked file.
        let expected = format!("{}\n{}", extension_fingerprint(), omp_extension_rule_body());
        assert_eq!(
            tracked, expected,
            "run `mx install omp` in a scratch root; keep the header line, restore \
             __MX_BIN__, and leave the injected rule in place"
        );
        assert!(
            include_str!("../AGENTS.md").contains(&instructions_text()),
            "regenerate the <!-- mx:begin --> block in AGENTS.md (mx install <harness>)"
        );
    }

    #[test]
    fn codex_timeout_outlives_wait_workers() {
        const _: () = assert!(TOOL_TIMEOUT_SEC > WAIT_WORKERS_MAX_SEC);
    }

    #[test]
    fn instructions_are_merged_once() {
        let root = crate::util::TempRoot::new("instr");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("AGENTS.md"), "# Existing project rules\n").unwrap();
        write_instructions(&root, "AGENTS.md").unwrap();
        write_instructions(&root, "AGENTS.md").unwrap();
        let text = std::fs::read_to_string(root.join("AGENTS.md")).unwrap();
        assert!(text.contains("# Existing project rules"));
        assert_eq!(text.matches(INSTRUCTIONS_BEGIN).count(), 1);
        assert!(text.contains("spawn_worker"));
        assert!(text.contains("wait_workers"));
    }

    #[test]
    fn instruction_splice_stays_idempotent() {
        let root = crate::util::TempRoot::new("instr-idem");
        let path = root.join("AGENTS.md");
        // The shape AGENTS.md really has: the generated block, then project
        // rules. Splitting the block off without rebuilding the separator made
        // every run add one blank line here.
        std::fs::write(
            &path,
            format!("{}\n\n# Existing project rules\n", instructions_text()),
        )
        .unwrap();
        write_instructions(&root, "AGENTS.md").unwrap();
        let first = std::fs::read(&path).unwrap();
        write_instructions(&root, "AGENTS.md").unwrap();
        let second = std::fs::read(&path).unwrap();
        assert_eq!(
            first,
            second,
            "the second run changed the file:\n{}",
            String::from_utf8_lossy(&second)
        );
        let text = String::from_utf8(second).unwrap();
        assert_eq!(text.matches(INSTRUCTIONS_END).count(), 1);
        assert!(
            text.contains(&format!("{}\n\n# Existing project rules", INSTRUCTIONS_END)),
            "expected exactly one blank line after the marker:\n{text}"
        );
        assert!(
            !text.contains("\n\n\n"),
            "found three consecutive newlines:\n{text}"
        );
    }

    #[test]
    fn claude_pins_the_worker_tmux_socket() {
        let root = temp_root("mcpsock");
        let setup = setup_in(
            &root,
            "claude",
            "child",
            "parent",
            &root,
            "mx-socket",
            &crate::policy::ToolPolicy::all(),
        )
        .unwrap();
        // Claude's argv carries the config file, not the server args: the
        // socket must be inside the generated mcpServers entry.
        let text = std::fs::read_to_string(&setup.files[0]).unwrap();
        assert!(text.contains("\"--socket\""), "{text}");
        assert!(text.contains("mx-socket"), "{text}");
    }

    #[test]
    fn codex_pins_the_worker_tmux_socket() {
        let root = temp_root("mcpsockx");
        let setup = setup_in(
            &root,
            "codex",
            "child",
            "parent",
            &root,
            "mx-socket",
            &crate::policy::ToolPolicy::all(),
        )
        .unwrap();
        let joined = setup.args.join(" ");
        assert!(joined.contains("\"--socket\",\"mx-socket\""), "{joined}");
    }
}

/// True when a TOML table header names the mx server exactly, so a different
/// server whose name merely starts with `mx` (`[mcp_servers.mx-backup]`) is
/// kept. A trailing comment and quoted keys are accepted.
fn is_mx_server_table(trimmed: &str) -> bool {
    let Some(inner) = trimmed.strip_prefix('[') else {
        return false;
    };
    let Some(end) = inner.find(']') else {
        return false;
    };
    inner[..end]
        .trim()
        .chars()
        .filter(|c| *c != '"')
        .eq("mcp_servers.mx".chars())
}

/// Rewrite a Codex config so the mx table is current and
/// `developer_instructions` sits at the root, before any table header.
///
/// TOML binds a key to the last opened table: writing the key at EOF put it
/// under `[mcp_servers.mx]`, where Codex ignored it.
pub(crate) fn rewrite_codex_config(existing: &str, mcp_block: &str, note: &str) -> String {
    // Keep the file's structure intact: root keys stay before the first table,
    // comments stay where they are, and only the mx table plus any
    // developer_instructions line are replaced.
    let mut kept: Vec<String> = Vec::new();
    let mut skipping_mx = false;
    let mut first_table = None;
    let mut lines = existing.lines().peekable();
    while let Some(line) = lines.next() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            skipping_mx = is_mx_server_table(trimmed);
            if !skipping_mx && first_table.is_none() {
                first_table = Some(kept.len());
            }
            if skipping_mx {
                continue;
            }
            kept.push(line.to_string());
            continue;
        }
        if skipping_mx {
            continue;
        }
        if trimmed.starts_with("developer_instructions")
            || trimmed.contains("mcp_servers.mx.developer_instructions")
        {
            // A multi-line TOML value ("""…""") spans several lines. Skipping
            // only the key line leaves the body orphaned and corrupts the file.
            if let Some(rest) = trimmed.split_once('=').map(|(_, v)| v.trim_start()) {
                if rest.starts_with("\"\"\"") || rest.starts_with("'''") {
                    let delim = &rest[..3];
                    let closed = rest.len() > 3 && rest[3..].contains(delim);
                    if !closed {
                        for next in lines.by_ref() {
                            if next.contains(delim) {
                                break;
                            }
                        }
                    }
                }
            }
            continue;
        }
        kept.push(line.to_string());
    }
    while kept.last().map(|l| l.trim().is_empty()).unwrap_or(false) {
        kept.pop();
    }
    let note_line = format!("developer_instructions = {}", toml_string(note));
    match first_table {
        Some(idx) => {
            kept.insert(idx, note_line);
            kept.insert(idx + 1, String::new());
        }
        None => {
            if !kept.is_empty() {
                kept.push(String::new());
            }
            kept.push(note_line);
        }
    }
    let mut out = kept.join("\n");
    // Collapse the blank runs introduced by removing the old table in a single
    // pass: keep at most two consecutive newlines, dropping the rest. This is
    // equivalent to repeatedly replacing "\n\n\n" with "\n\n" without the
    // quadratic re-scan of the whole buffer each round.
    {
        let mut collapsed = String::with_capacity(out.len());
        let mut run = 0u32;
        for ch in out.chars() {
            if ch == '\n' {
                run += 1;
                if run <= 2 {
                    collapsed.push(ch);
                }
            } else {
                run = 0;
                collapsed.push(ch);
            }
        }
        out = collapsed;
    }
    out.push_str("\n\n");
    out.push_str(mcp_block.trim_start_matches('\n').trim_end());
    out.push('\n');
    out
}

#[cfg(test)]
mod codex_rewrite_tests {
    use super::*;

    /// The exact note mx ships, through the exact serializer, back through the
    /// exact string parser the config loader uses. `codex_note_stays_on_one_line`
    /// only proves the note has no newline; this proves a Codex session actually
    /// reads back the rule rather than a truncated or mis-escaped string.
    #[test]
    fn the_shipped_note_survives_the_codex_round_trip() {
        let note = prompt_note();
        let out = rewrite_codex_config(
            "model = \"x\"\n",
            "\n[mcp_servers.mx]\ncommand = \"mx\"\n",
            &note,
        );
        let line = out
            .lines()
            .find_map(|l| l.strip_prefix("developer_instructions = "))
            .expect("the note line is gone");
        assert_eq!(
            crate::config::unquote(line).unwrap(),
            note,
            "the Codex note does not survive its own TOML quoting"
        );
    }

    #[test]
    fn developer_instructions_stay_at_root() {
        let existing = "model = \"x\"\n\n[features]\nhooks = true\n\n[history]\npersist = true\n";
        let out = rewrite_codex_config(existing, "\n[mcp_servers.mx]\ncommand = \"mx\"\n", "NOTE");
        let root_part = out.split("\n[").next().unwrap();
        assert!(
            root_part.contains("developer_instructions = \"NOTE\""),
            "{out}"
        );
        assert!(out.contains("[features]"));
        assert!(out.contains("[history]"));
        assert!(out.contains("[mcp_servers.mx]"));
        // The note must not appear inside any table.
        let in_tables = out.split("\n[").skip(1).collect::<Vec<_>>().join("\n[");
        assert!(!in_tables.contains("developer_instructions"), "{out}");
    }

    #[test]
    fn misplaced_mx_instructions_are_removed() {
        let existing = "[mcp_servers.mx]\ncommand = \"old\"\ndeveloper_instructions = \"old\"\n\n[features]\nhooks = true\n";
        let out = rewrite_codex_config(existing, "\n[mcp_servers.mx]\ncommand = \"mx\"\n", "NOTE");
        assert_eq!(out.matches("developer_instructions").count(), 1, "{out}");
        assert!(out.contains("[features]"));
    }

    #[test]
    fn rewrite_is_idempotent() {
        let existing = "model = \"x\"\n\n[tui]\npet = \"cat\"\n";
        let block = "\n[mcp_servers.mx]\ncommand = \"mx\"\n";
        let once = rewrite_codex_config(existing, block, "NOTE");
        let twice = rewrite_codex_config(&once, block, "NOTE");
        assert_eq!(once, twice);
        assert_eq!(twice.matches("[mcp_servers.mx]").count(), 1);
        assert_eq!(twice.matches("developer_instructions").count(), 1);
        let root = twice.split("\n[").next().unwrap();
        assert!(root.contains("developer_instructions"));
    }

    /// `[mcp_servers.mx-backup]` is another server: only the exact `mx` table
    /// is mx's to replace.
    #[test]
    fn a_similarly_named_server_is_kept() {
        let existing = "[mcp_servers.mx-backup]\ncommand = \"backup\"\n\n[mcp_servers.mx]\ncommand = \"old\"\n";
        let out = rewrite_codex_config(existing, "\n[mcp_servers.mx]\ncommand = \"mx\"\n", "NOTE");
        assert!(out.contains("[mcp_servers.mx-backup]"), "{out}");
        assert!(out.contains("command = \"backup\""), "{out}");
        assert_eq!(out.matches("[mcp_servers.mx]").count(), 1, "{out}");
        assert!(!out.contains("command = \"old\""), "{out}");
    }
}
