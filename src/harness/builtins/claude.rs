//! Claude Code: the launch spec and the driver.
//!
//! A worker is controlled through the mx CLI only. What lives here is the
//! launch spec (`claude` argv, brief, model aliases), the `mx install` hook,
//! which writes the project instruction block and nothing else, and the purge
//! of the per-worker wiring file an older mx left behind.
use std::path::{Path, PathBuf};

use crate::harness::ctx::{has_flag, is_command, HarnessCtx, HarnessDriver, Saved, SpawnPlan};
use crate::util::display_safe;

use super::{Builtin, HarnessSpec};

const SPEC: HarnessSpec = HarnessSpec {
    name: "claude",
    label: "Claude Code",
    command: "claude",
    args: &[],
    prompt: "{task}",
    brief_args: &["--append-system-prompt", "{brief}"],
    resume_args: &[],
    model_args: &["--model", "{model}"],
    // Claude's documented aliases, newest first. Documentary only: `claude`
    // is not installed on this machine, so these were not re-verified here.
    models: &["sonnet", "opus", "haiku"],
    models_command: &[],
    models_json_key: "",
    models_column: 0,
    models_skip_lines: 0,
    instructions_file: "CLAUDE.md",
};

pub(crate) static BUILTIN: Builtin = Builtin {
    spec: &SPEC,
    aliases: &[],
    driver: &Driver,
};

struct Driver;

/// Flags of a user's own `args` that already choose the conversation.
const CONVERSATION_FLAGS: &[&str] = &["--session-id", "--resume", "-r", "--continue", "-c"];

impl HarnessDriver for Driver {
    fn spawn_plan(&self, ctx: &HarnessCtx<'_>) -> Result<SpawnPlan, String> {
        if ctx.conversation.is_empty()
            || !is_command(ctx.command, SPEC.command)
            || has_flag(ctx.args, CONVERSATION_FLAGS)
        {
            return Ok(SpawnPlan::default());
        }
        let flag = if ctx.resume {
            "--resume"
        } else {
            "--session-id"
        };
        Ok(SpawnPlan {
            args: vec![flag.to_string(), ctx.conversation.to_string()],
        })
    }

    fn saved_conversation(&self, ctx: &HarnessCtx<'_>) -> Saved {
        if has_flag(ctx.args, CONVERSATION_FLAGS) {
            Saved::No("its configured args choose the conversation")
        } else if !is_command(ctx.command, SPEC.command) {
            Saved::No("its command is not `claude` itself, so mx gives it no session flags")
        } else if ctx.conversation.is_empty() {
            Saved::No("it was started by an mx that did not record its conversation")
        } else if conversation_file(ctx.dir, ctx.conversation).is_some_and(|file| file.is_file()) {
            Saved::Yes
        } else {
            // `--resume` with an unknown id exits at once.
            Saved::No("Claude Code has no saved conversation for it")
        }
    }

    fn purge_per_worker(&self, root: &Path, worker: &str) -> Result<(), String> {
        purge_claude_mcp_config(root, worker)
    }
}

/// Where Claude Code keeps conversation `id` of a session started in `dir`. A
/// very long `dir` gets another name there: it then reads as not saved.
fn conversation_file(dir: &Path, id: &str) -> Option<PathBuf> {
    let config = std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| crate::util::home_dir().map(|home| home.join(".claude")))?;
    // One `-` for each UTF-16 unit, as its JavaScript replaces them.
    let mut project = String::new();
    for c in dir.to_str()?.chars() {
        if c.is_ascii_alphanumeric() {
            project.push(c);
        } else {
            project.extend(std::iter::repeat_n('-', c.len_utf16()));
        }
    }
    Some(
        config
            .join("projects")
            .join(project)
            .join(format!("{id}.jsonl")),
    )
}

/// The per-worker Claude Code MCP file a pre-removal mx wrote for `worker`
/// under `root`: `<state>/mcp/claude-<slug>.json`. One derivation for the
/// purger, so forget removes exactly the file an older spawn created, never a
/// neighbour.
fn claude_mcp_file(root: &Path, worker: &str) -> PathBuf {
    crate::util::project_state_dir(root)
        .join("mcp")
        .join(format!(
            "claude-{}.json",
            crate::util::slugify(&crate::util::session_key(worker, root))
        ))
}

/// Remove the per-worker Claude MCP json an older mx wrote for this worker
/// under this root (LC-10).
///
/// The current mx writes no MCP wiring, but a file left by an upgraded binary
/// must still disappear on forget: nothing reads it any more, so leaving it
/// behind contradicts the record being gone. Ownership is the derived filename
/// alone: it embeds the worker/root session key, so it can only be the file mx
/// wrote for this incarnation. A missing file is already the purged state; any
/// other removal failure is propagated so a forget never reports success over a
/// surviving file.
pub(crate) fn purge_claude_mcp_config(root: &Path, worker: &str) -> Result<(), String> {
    let file = claude_mcp_file(root, worker);
    match std::fs::remove_file(&file) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!(
            "cannot remove {}: {}",
            display_safe(&file.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::purge_claude_mcp_config;

    #[test]
    fn purge_claude_mcp_config_removes_only_the_per_worker_file() {
        let root = crate::util::TempRoot::new("mcpcl-purge");
        let file = super::claude_mcp_file(&root, "reviewer");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "{\"mcpServers\":{}}").unwrap();
        assert!(file.is_file(), "the fixture must exist");
        // Shared project wiring in the same root must survive the purge.
        let shared = root.join(".mcp.json");
        std::fs::write(&shared, "{\"mcpServers\":{}}").unwrap();
        purge_claude_mcp_config(&root, "reviewer").unwrap();
        assert!(!file.exists(), "the per-worker json survived the purge");
        assert!(shared.is_file(), "shared .mcp.json was purged");
        // Idempotent: a second forget of the same name is already clean.
        purge_claude_mcp_config(&root, "reviewer").unwrap();
    }

    #[test]
    fn install_claude_writes_the_instructions_block_only() {
        let root = crate::util::TempRoot::new("cl-install");
        let file = crate::harness::instructions_file(Some("claude")).unwrap();
        crate::config::instructions::write_instructions(&root, file).unwrap();
        assert!(root.join("CLAUDE.md").exists());
        let written: Vec<String> = std::fs::read_dir(root.path())
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name != "CLAUDE.md")
            .collect();
        assert!(
            written.is_empty(),
            "install must write nothing but the instructions block: {written:?}"
        );
    }
}
