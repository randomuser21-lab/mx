//! Prime Agent reads `mcpServers` from its *user-level* settings only: project
//! settings are loaded but `mcp_servers` is nulled there so a checkout cannot
//! select a process. The worker identity therefore rides in `env` references
//! that Prime resolves against the worker's own environment when it spawns the
//! server.
use std::path::PathBuf;

use crate::harness::HarnessCtx;
use crate::registry::Json;
use crate::util::{atomic_write, display_safe};

use super::capabilities::TOOL_TIMEOUT_SEC;
use super::common::{lock_config, read_or_empty};
use super::setup::McpSetup;

pub(crate) fn prime_setup(ctx: &HarnessCtx) -> Result<McpSetup, String> {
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

#[cfg(test)]
mod tests {
    use super::*;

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
    fn prime_setup_accepts_an_empty_mcp_servers_table() {
        let text = merge_prime_settings(r#"{"mcpServers":{}}"#, "/opt/mx").unwrap();
        assert!(text.contains("\"mx\""), "{text}");
        // No pinned root or cwd: the entry is global and project-agnostic.
        assert!(!text.contains("--root"), "{text}");
        assert!(!text.contains("\"cwd\""), "{text}");
    }
}
