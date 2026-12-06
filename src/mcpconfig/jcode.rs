//! jcode reads project-local servers from `.jcode/mcp.json`. The daemon socket
//! is isolated per worker by the driver's spawn plan; the shared default daemon
//! would hand every worker the identity of whichever client started it. jcode
//! forwards its environment to the stdio child, so identity stays implicit in
//! MX_AGENT and MX_PARENT.
use crate::harness::HarnessCtx;
use crate::registry::Json;

use super::common::merge_mcp_server;
use super::setup::McpSetup;

/// jcode's entry. jcode forwards its environment to the stdio child, so
/// identity stays implicit in MX_AGENT and MX_PARENT.
pub(crate) fn jcode_mcp_entry(mx: &str) -> Json {
    Json::Object(vec![
        ("command".into(), Json::String(mx.to_string())),
        ("args".into(), Json::Array(vec![Json::String("mcp".into())])),
        ("env".into(), Json::Object(Vec::new())),
    ])
}

pub(crate) fn jcode_setup(ctx: &HarnessCtx) -> Result<McpSetup, String> {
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

#[cfg(test)]
mod tests {
    use super::super::setup::setup_in;
    use super::*;

    #[test]
    fn jcode_setup_writes_the_project_file_and_leaves_identity_to_env() {
        let root = crate::util::TempRoot::new("mcppjc");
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
}
