//! `OpenCode` has no per-launch flag for an MCP server: it reads `opencode.json`
//! from the directory it starts in and from `.opencode/opencode.json`, which
//! takes precedence. The per-worker wiring writes that second file, so a worker
//! gets its own server entry without touching the project's shared
//! `opencode.json` — and the entry is identical for every worker anyway, since
//! identity travels through the environment (`{env:...}`).
//!
//! Everything OpenCode-specific lives here: the launch spec, the driver (MCP
//! wiring, `mx install`, login check) and the doctor wiring path.
use std::path::{Path, PathBuf};

use crate::harness::ctx::{HarnessCtx, HarnessDriver, LoginCheck};
use crate::mcpconfig::capabilities::TOOL_TIMEOUT_SEC;
use crate::mcpconfig::common::{lock_config, read_or_empty};
use crate::mcpconfig::install::install_result;
use crate::mcpconfig::setup::McpSetup;
use crate::registry::Json;
use crate::util::{atomic_write, display_safe};

use super::{Builtin, HarnessSpec};

const SPEC: HarnessSpec = HarnessSpec {
    name: "opencode",
    label: "OpenCode",
    command: "opencode",
    // OpenCode 2.4.2's TUI takes the first free argument as the directory
    // to start in, so the task rides in `--prompt` instead of being typed
    // into the composer. `--session ses_<name>` creates the session on the
    // first launch and continues it on a restart: the id is stable per
    // worker, so a restart resumes the same conversation and re-sends the
    // task from these args (resume_args stays empty).
    //
    // The TUI has no system-prompt flag, so the brief rides in the same
    // `--prompt` value, ahead of the task -- the free-pi precedent
    // (brief + task as user text, `worker/session.rs`) without typing
    // anything. It stays strictly per-worker (this session's argv, no
    // shared instructions file) and, with `resume_args` empty, a restart
    // re-sends brief + task together. When the brief is disabled it
    // expands empty and only the `Your first task:` label remains ahead
    // of the task (pinned in `harness::tests`).
    args: &[
        "--prompt",
        "{brief}\n\nYour first task:\n{task}",
        "--session",
        "ses_{session}",
    ],
    prompt: "",
    // No system-prompt flag to fill: the brief is delivered through the
    // `{brief}` placeholder in `args` above, never through a file the
    // spawn writes (`brief_args` would also be skipped for an empty brief,
    // which the `--prompt` template cannot conditionalize away).
    brief_args: &[],
    resume_args: &[],
    // The bare `opencode` TUI has no --model flag; only `opencode run`
    // accepts it, and that subcommand exits after one answer. Empty
    // model_args makes `--model` a clean refusal instead of a pane that
    // dies at launch.
    model_args: &[],
    models: &[],
    models_command: &["opencode", "models"],
    models_json_key: "",
    models_column: 0,
    models_skip_lines: 0,
};

pub(crate) static BUILTIN: Builtin = Builtin {
    spec: &SPEC,
    aliases: &["open-code", "open_code"],
    driver: &Driver,
    wiring_path: Some(wiring_path),
};

/// `OpenCode`'s persistent wiring is the project `opencode.json`: the file
/// `mx install opencode` writes.
fn wiring_path(root: &Path) -> (&'static str, PathBuf) {
    ("project", root.join("opencode.json"))
}

/// Both project locations `OpenCode` loads its MCP servers from: the install
/// target above and the `.opencode/opencode.json` a spawn's setup writes
/// (the higher-precedence file, see the module doc). Doctor accepts either
/// (HA-02); the install target stays first because it is the path shown
/// when neither exists yet.
pub(crate) fn wiring_paths(root: &Path) -> (&'static str, Vec<PathBuf>) {
    (
        "project",
        vec![
            root.join("opencode.json"),
            root.join(OPENCODE_PROJECT_CONFIG),
        ],
    )
}

struct Driver;

impl HarnessDriver for Driver {
    fn setup_mcp(&self, ctx: &HarnessCtx<'_>) -> Result<McpSetup, String> {
        // OpenCode reads the configuration of the directory it starts in and does
        // not walk up, so the file belongs beside the worker's own working
        // directory: `-d DIR` may point anywhere.
        let file = ctx.dir.join(OPENCODE_PROJECT_CONFIG);
        write_opencode_config(&file, &HarnessCtx::mx(), ctx.root, ctx.dir)?;
        Ok(McpSetup {
            args: vec![],
            files: vec![file],
        })
    }

    fn install(&self, _name: &str, root: &Path) -> Result<Vec<PathBuf>, String> {
        // OpenCode has no CLI flag that injects an MCP server for one launch:
        // the server list is read from `opencode.json`. Same document the
        // per-worker wiring writes, minus the worker.
        let file = root.join("opencode.json");
        let mx = crate::mcpconfig::mx_binary().display().to_string();
        write_opencode_config(&file, &mx, root, root)?;
        install_result(root, vec![file], "AGENTS.md")
    }

    fn submit_presses(&self) -> u8 {
        // Unused: the task is delivered in argv, so no Enter is pressed.
        0
    }

    fn login_check(&self) -> Option<LoginCheck> {
        Some(LoginCheck {
            path: opencode_config_home().join("auth.json"),
            hint: "run `opencode auth login` and pick a provider",
        })
    }
}

/// `$XDG_CONFIG_HOME/opencode`, else `~/.config/opencode`.
///
/// The one directory `OpenCode` reads both `opencode.json` and `auth.json` from,
/// so the install path and the doctor login check cannot disagree.
pub(crate) fn opencode_config_home() -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| crate::util::home_dir().map(|home| home.join(".config")))
        .unwrap_or_else(|| PathBuf::from(".config"));
    base.join("opencode")
}

/// `OpenCode`'s entry. The server list lives under `mcp.servers`, not
/// `mcpServers`, and the entry is shared by every worker: identity rides in
/// `environment`, which each worker's own process fills in.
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
        ("cwd".into(), Json::String(dir.display().to_string())),
        (
            "environment".into(),
            Json::Object(vec![
                env_var("MX_PROJECT"),
                env_var("MX_AGENT"),
                env_var("MX_PARENT"),
                env_var("MX_TMUX_SOCKET"),
                env_var("MX_TOOLS"),
            ]),
        ),
        (
            "timeout".into(),
            Json::Number((TOOL_TIMEOUT_SEC * 1000).to_string()),
        ),
        ("codemode".into(), Json::Bool(false)),
    ])
}

/// Merge the `mx` server into `OpenCode`'s `mcp.servers` table.
fn merge_opencode_config(existing: &str, entry: Json) -> Result<String, String> {
    let mut value = if existing.trim().is_empty() {
        Json::Object(Vec::new())
    } else {
        Json::parse(existing).map_err(|e| display_safe(&e, false))?
    };
    let Json::Object(top) = &mut value else {
        return Err("opencode.json must contain a JSON object".to_string());
    };
    let mcp = if let Some(i) = top.iter().position(|(k, _)| k == "mcp") { match &mut top[i].1 {
        Json::Object(items) => items,
        _ => return Err("the mcp setting must be a JSON object".to_string()),
    } } else {
        top.push(("mcp".to_string(), Json::Object(Vec::new())));
        match &mut top.last_mut().unwrap().1 {
            Json::Object(items) => items,
            _ => unreachable!(),
        }
    };
    let servers = if let Some(i) = mcp.iter().position(|(k, _)| k == "servers") { match &mut mcp[i].1 {
        Json::Object(items) => items,
        _ => return Err("the mcp.servers setting must be a JSON object".to_string()),
    } } else {
        mcp.push(("servers".to_string(), Json::Object(Vec::new())));
        match &mut mcp.last_mut().unwrap().1 {
            Json::Object(items) => items,
            _ => unreachable!(),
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

/// The project config `OpenCode` loads with the highest precedence.
const OPENCODE_PROJECT_CONFIG: &str = ".opencode/opencode.json";

/// Write one `OpenCode` configuration file, keeping every other key and server.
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
    use super::*;
    use crate::mcpconfig::setup::setup_in;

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
        assert_eq!(field("type").as_str(), Some("local"));
        let command = field("command").as_array_strings().unwrap();
        assert_eq!(command[1], "mcp");
        assert!(command.contains(&"--root".to_string()), "{command:?}");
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
        assert_eq!(field("timeout").as_u64(), Some(TOOL_TIMEOUT_SEC * 1000));
        assert_eq!(field("codemode").as_bool(), Some(false));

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
