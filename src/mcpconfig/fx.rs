//! fx reads user-level servers from `~/.fx/mcp.json`; its project `.mcp.json`
//! servers need an interactive approval, and the global file wins a name
//! collision, so the worker entry belongs here. fx gives an MCP child a
//! *minimal* environment, so identity rides in `${VAR}` references its own
//! loader expands from the worker's environment.
use std::path::PathBuf;

use crate::harness::HarnessCtx;
use crate::registry::Json;

use super::common::merge_mcp_server;
use super::setup::McpSetup;

/// fx's user-level MCP file, honouring `$FX_HOME` like the CLI does.
pub(crate) fn fx_mcp_path() -> Result<PathBuf, String> {
    if let Some(home) = std::env::var_os("FX_HOME").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(home).join("mcp.json"));
    }
    crate::util::home_dir()
        .map(|home| home.join(".fx").join("mcp.json"))
        .ok_or_else(|| "cannot locate HOME or FX_HOME".to_string())
}

/// fx's entry. fx gives an MCP child a *minimal* environment (HOME, PATH,
/// PWD, TERM, USER), so identity cannot be inherited: `${VAR}` in an `env`
/// value is expanded by fx's own loader from the fx process's environment,
/// which is the worker's. `:-` keeps a standalone fx (no mx variables) from
/// failing the whole server on a missing reference.
pub(crate) fn fx_mcp_entry(mx: &str) -> Json {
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

pub(crate) fn fx_setup(ctx: &HarnessCtx) -> Result<McpSetup, String> {
    let file = merge_mcp_server(&fx_mcp_path()?, true, fx_mcp_entry(&ctx.mx()))?;
    Ok(McpSetup {
        args: vec![],
        files: vec![file],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let root = crate::util::TempRoot::new("mcppfx");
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
}
