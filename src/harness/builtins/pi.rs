//! Pi discovers `.pi/mcp.json` in a trusted project and also lets an extension
//! register a server for the current session. The project file makes
//! `pi mcp list` work; the explicitly loaded extension carries this worker's own
//! --self/--parent and still works when Pi runs from a subdirectory or before
//! the project is trusted.
//!
//! Everything Pi-specific lives here: the launch spec, the driver (MCP wiring +
//! `mx install`) and the doctor wiring path.
use std::path::{Path, PathBuf};

use crate::harness::ctx::{HarnessCtx, HarnessDriver};
use crate::mcpconfig::capabilities::TOOL_TIMEOUT_SEC;
use crate::mcpconfig::common::merge_mcp_server;
use crate::mcpconfig::install::install_result;
use crate::mcpconfig::setup::McpSetup;
use crate::registry::Json;
use crate::util::{atomic_write, display_safe};

use super::{Builtin, HarnessSpec};

const SPEC: HarnessSpec = HarnessSpec {
    name: "pi",
    label: "Pi",
    command: "pi",
    args: &[],
    prompt: "{task}",
    brief_args: &["--append-system-prompt", "{brief}"],
    resume_args: &[],
    // pi 1.7.0 documents `--model <pattern>` (provider/id, globs, fuzzy)
    // and parses it before it validates the value, so the flag is real.
    model_args: &["--model", "{model}"],
    models: &[],
    // `pi --list-models` prints the same fixed-width table as unharnessed:
    // `provider  model  context  max-out  thinking  images` plus one header
    // row, so the model id is column 2 after one skipped line.
    models_command: &["pi", "--list-models"],
    models_json_key: "",
    models_column: 2,
    models_skip_lines: 1,
};

pub(crate) static BUILTIN: Builtin = Builtin {
    spec: &SPEC,
    aliases: &[],
    driver: &Driver,
    wiring_path: Some(wiring_path),
};

/// Pi's persistent wiring is the project `.pi/mcp.json`.
fn wiring_path(root: &Path) -> (&'static str, PathBuf) {
    ("project", root.join(PI_MCP_FILE))
}

struct Driver;

impl HarnessDriver for Driver {
    fn setup_mcp(&self, ctx: &HarnessCtx<'_>) -> Result<McpSetup, String> {
        let mx_s = HarnessCtx::mx();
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

    fn install(&self, _name: &str, root: &Path) -> Result<Vec<PathBuf>, String> {
        // `mx install pi` is the persistent counterpart of the per-worker
        // wiring: the project MCP file is discovered by `pi mcp list`, and
        // `.pi/extensions` makes the tools available to any Pi started in
        // the project, including one launched outside mx.
        let dir = root.join(".pi").join("extensions");
        crate::util::ensure_dir(&dir).map_err(|e| {
            format!(
                "cannot create {}: {}",
                display_safe(&dir.display().to_string(), false),
                display_safe(&e.to_string(), false)
            )
        })?;
        let file = dir.join("mx-pi.ts");
        let mx = crate::mcpconfig::mx_binary().display().to_string();
        write_pi_extension(&file, &mx)?;
        let mcp_file = write_pi_mcp_config(root, &mx)?;
        install_result(root, vec![file, mcp_file], "AGENTS.md")
    }
}

/// Path Pi reads for project-scoped MCP servers, relative to the project root.
pub(crate) const PI_MCP_FILE: &str = ".pi/mcp.json";

pub(crate) fn write_pi_extension(path: &Path, mx: &str) -> Result<(), String> {
    // Pi loads this file with -e; the placeholder only needs JavaScript
    // string escaping, not shell quoting.
    let body = include_str!("../../../tools/mx-pi.ts").replacen(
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
/// worker's environment, and `mx mcp` falls back to `MX_AGENT/MX_PARENT`.
///
/// The tmux socket is deliberately not baked into `args` either (HA-05,
/// documented rather than aligned): this entry is the persistent project
/// file, shared with Pi sessions launched outside mx, so a `--socket`
/// written at install or spawn time would pin every later session to that
/// one server. It does not need to be: every spawn's launch environment
/// exports `MX_TMUX_SOCKET` (`worker::spawn_support::build_envs`), the
/// stdio child inherits it with the rest of the worker environment, and
/// mx's socket resolution falls back to that variable. free-pi reuses
/// this entry, so the same reasoning covers it.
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
    merge_mcp_server(&root.join(PI_MCP_FILE), false, pi_mcp_entry(mx, root))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcpconfig::setup::setup_in;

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
        assert!(!args.iter().any(|a| a.contains("${")), "{args:?}");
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
        assert!(Json::parse(&text).is_ok());
    }
}
