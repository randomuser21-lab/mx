//! OpenCode has no per-launch flag for an MCP server: it reads `opencode.json`
//! from the directory it starts in and from `.opencode/opencode.json`, which
//! takes precedence. The per-worker wiring writes that second file, so a worker
//! gets its own server entry without touching the project's shared
//! `opencode.json` — and the entry is identical for every worker anyway, since
//! identity travels through the environment (`{env:...}`).
use std::path::{Path, PathBuf};

use crate::harness::HarnessCtx;
use crate::registry::Json;
use crate::util::{atomic_write, display_safe};

use super::capabilities::TOOL_TIMEOUT_SEC;
use super::common::{lock_config, read_or_empty};
use super::setup::McpSetup;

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

pub(crate) fn opencode_setup(ctx: &HarnessCtx) -> Result<McpSetup, String> {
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

#[cfg(test)]
mod tests {
    use super::super::setup::setup_in;
    use super::*;

    #[test]
    fn opencode_setup_writes_mcp_servers_with_environment_identity() {
        let root = crate::util::TempRoot::new("mcppoc");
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
}
