//! Claude Code: MCP servers come from `--mcp-config`, and `--strict-mcp-config`
//! keeps a worker's toolset deterministic (no project `.mcp.json` approval
//! prompt can stall a fresh session). Identity travels in argv because an MCP
//! child's environment is not part of Claude's documented contract.
//!
//! Everything Claude-specific lives here: the launch spec, the driver (spawn
//! wiring + `mx install`), and the doctor wiring path.
use std::path::{Path, PathBuf};

use crate::harness::ctx::{HarnessCtx, HarnessDriver};
use crate::mcpconfig::capabilities::TOOL_TIMEOUT_SEC;
use crate::mcpconfig::common::{identity_args, lock_config, mx_binary, read_or_empty};
use crate::mcpconfig::install::install_result;
use crate::mcpconfig::setup::McpSetup;
use crate::registry::Json;
use crate::util::{atomic_write, display_safe};

use super::{Builtin, HarnessSpec};

const SPEC: HarnessSpec = HarnessSpec {
    name: "claude",
    label: "Claude Code",
    command: "claude",
    args: &[],
    prompt: "{task}",
    // Claude's documented aliases, newest first.
    brief_args: &["--append-system-prompt", "{brief}"],
    resume_args: &[],
    model_args: &["--model", "{model}"],
    models: &["sonnet", "opus", "haiku"],
    models_command: &[],
    models_json_key: "",
    models_column: 0,
    models_skip_lines: 0,
};

pub(crate) static BUILTIN: Builtin = Builtin {
    spec: &SPEC,
    aliases: &[],
    driver: &Driver,
    wiring_path: Some(wiring_path),
};

/// Claude's persistent wiring is the project `.mcp.json` `mx install
/// claude` writes (HA-03). It used to be `None`, so doctor reported n/a
/// for a file that really persists - and a stale mx binary inside it
/// stayed invisible. A spawned worker still gets its own strict
/// per-worker `--mcp-config` (see `setup_mcp`); this path is the
/// standalone-launch integration.
fn wiring_path(root: &Path) -> (&'static str, PathBuf) {
    ("project", root.join(".mcp.json"))
}

struct Driver;

impl HarnessDriver for Driver {
    fn setup_mcp(&self, ctx: &HarnessCtx<'_>) -> Result<McpSetup, String> {
        let mx_s = HarnessCtx::mx();
        let file = claude_mcp_file(ctx.root, ctx.worker);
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

    fn install(&self, _name: &str, root: &Path) -> Result<Vec<PathBuf>, String> {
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
            // Explicit, and the same ceiling the per-worker file carries
            // (HA-05): without it the installed entry silently inherits
            // Claude's own default timeout, which need not outlive the
            // longest `wait_workers` request the way
            // `TOOL_TIMEOUT_SEC` is sized to (capabilities).
            Some(TOOL_TIMEOUT_SEC * 1000),
        )
        .map_err(|e| {
            format!(
                "cannot update {}: {}",
                display_safe(&file.display().to_string(), false),
                display_safe(&e, false)
            )
        })?;
        atomic_write(&file, &body).map_err(|e| {
            format!(
                "cannot write {}: {}",
                display_safe(&file.display().to_string(), false),
                display_safe(&e.to_string(), false)
            )
        })?;
        // Claude Code reads CLAUDE.md as its project memory file.
        install_result(root, vec![file], "CLAUDE.md")
    }
}

/// The per-worker Claude Code MCP file for `worker` under `root`:
/// `<state>/mcp/claude-<slug>.json`, the file `setup_mcp` hands to
/// `--mcp-config`. One derivation for writer and purger (LC-10) so forget
/// removes exactly the file spawn created, never a neighbour.
fn claude_mcp_file(root: &Path, worker: &str) -> PathBuf {
    crate::util::project_state_dir(root).join("mcp").join(format!(
        "claude-{}.json",
        crate::util::slugify(&crate::mcpconfig::session_key(worker, root))
    ))
}

/// Remove the per-worker Claude MCP json that `setup_mcp` wrote for this
/// worker under this root (LC-10).
///
/// Ownership is the derived filename alone: it embeds the worker/root session
/// key, so it can only be the file mx wrote for this incarnation. Shared
/// wiring is never touched: the project `.mcp.json` written by `mx install`
/// stays byte for byte. A missing file is already the purged state; any
/// other removal failure is propagated so a forget never reports success
/// over a surviving file.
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

/// The per-worker Claude Code MCP file. `--strict-mcp-config` limits the
/// session to this server, so each worker gets its own identity instead of
/// inheriting whichever project `.mcp.json` happens to be checked in.
fn claude_mcp_json(mx: &str, root: &Path, worker: &str, parent: &str, socket: &str) -> String {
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
    let servers = if let Some(i) = top.iter().position(|(k, _)| k == "mcpServers") { match &mut top[i].1 {
        Json::Object(items) => items,
        _ => return Err("the mcpServers setting must be a JSON object".to_string()),
    } } else {
        top.push(("mcpServers".to_string(), Json::Object(Vec::new())));
        match &mut top.last_mut().unwrap().1 {
            Json::Object(items) => items,
            _ => unreachable!(),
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

#[cfg(test)]
mod tests {
    use super::purge_claude_mcp_config;
    use crate::mcpconfig::capabilities::TOOL_TIMEOUT_SEC;
    use crate::mcpconfig::setup::setup_in;
    use crate::registry::Json;

    /// HA-05: the installed project `.mcp.json` must carry the same
    /// explicit timeout as the per-worker file, not Claude's default.
    #[test]
    fn claude_install_mcp_json_carries_the_explicit_timeout() {
        use super::HarnessDriver as _;
        let root = crate::util::TempRoot::new("instclaude");
        std::fs::create_dir_all(&root).unwrap();
        super::Driver.install("claude", &root).unwrap();
        let text = std::fs::read_to_string(root.join(".mcp.json")).unwrap();
        let parsed = Json::parse(&text).unwrap();
        let mx = parsed
            .as_object()
            .and_then(|o| o.iter().find(|(k, _)| k == "mcpServers"))
            .and_then(|(_, v)| v.as_object())
            .and_then(|o| o.iter().find(|(k, _)| k == "mx"))
            .map(|(_, v)| v.as_object().expect("mx entry is an object"))
            .expect("mx server missing");
        let timeout = mx
            .iter()
            .find(|(k, _)| k == "timeout")
            .and_then(|(_, v)| v.as_u64());
        assert_eq!(
            timeout,
            Some(TOOL_TIMEOUT_SEC * 1000),
            "installed .mcp.json must set the timeout explicitly: {text}"
        );
    }

    #[test]
    fn claude_gets_a_per_worker_config_and_strict_tools() {
        let root = crate::util::TempRoot::new("mcpc");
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
    fn purge_claude_mcp_config_removes_only_the_per_worker_file() {
        let root = crate::util::TempRoot::new("mcpcl-purge");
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
        let file = setup.files[0].clone();
        assert!(file.is_file(), "setup must write the per-worker file");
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
    fn install_claude_writes_a_project_mcp_json() {
        let root = crate::util::TempRoot::new("mcpci");
        std::fs::write(
            root.join(".mcp.json"),
            r#"{"mcpServers":{"keep":{"type":"http","url":"https://example.com/mcp"}}}"#,
        )
        .unwrap();
        crate::mcpconfig::install::install_into_harness(&root, "claude").unwrap();
        let text = std::fs::read_to_string(root.join(".mcp.json")).unwrap();
        assert!(text.contains("\"keep\""), "{text}");
        assert!(text.contains("\"mx\""), "{text}");
        assert!(root.join("CLAUDE.md").exists());
    }

    #[test]
    fn claude_pins_the_worker_tmux_socket() {
        let root = crate::util::TempRoot::new("mcpsock");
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
        let text = std::fs::read_to_string(&setup.files[0]).unwrap();
        assert!(text.contains("\"--socket\""), "{text}");
        assert!(text.contains("mx-socket"), "{text}");
    }
}
