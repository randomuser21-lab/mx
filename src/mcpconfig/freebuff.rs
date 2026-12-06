//! freebuff's MCP file lives in `.agents/mcp.json`, the only place its loader
//! reads project servers from. `--trust-agents` (see the shipped harness
//! config) is what skips its trust prompt.
use std::path::{Path, PathBuf};

use crate::harness::HarnessCtx;
use crate::registry::Json;

use super::common::merge_mcp_server;
use super::setup::McpSetup;

/// Path freebuff reads for project MCP servers. It scans `.agents` directories
/// (this project, its parent, then `$HOME`) for a `mcp.json`.
pub(crate) const FREEBUFF_MCP_FILE: &str = ".agents/mcp.json";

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

pub(crate) fn write_freebuff_mcp_config(root: &Path, mx: &str) -> Result<PathBuf, String> {
    merge_mcp_server(
        &root.join(FREEBUFF_MCP_FILE),
        false,
        freebuff_mcp_entry(mx, root),
    )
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

pub(crate) fn freebuff_setup(ctx: &HarnessCtx) -> Result<McpSetup, String> {
    let file = write_freebuff_mcp_config(ctx.root, &ctx.mx())?;
    Ok(McpSetup {
        args: vec![],
        files: vec![file],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
