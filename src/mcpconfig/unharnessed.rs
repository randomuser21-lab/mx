//! Unharnessed discovers `.unharnessed/settings.json` by walking up from the
//! directory it starts in. It gives a stdio MCP child a *minimal* environment
//! and forwards only the variables an entry references explicitly, with no
//! `:-` default, so identity is baked into argv (`--self`, `--parent`,
//! `--socket`) and the per-worker entry is written into the worker's own
//! working directory.
use std::path::PathBuf;

use crate::harness::HarnessCtx;
use crate::registry::Json;

use super::common::{identity_args, merge_mcp_server};
use super::setup::McpSetup;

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
pub(crate) fn unharnessed_mcp_entry(mx: &str, args: &[String]) -> Json {
    Json::Object(vec![
        ("type".into(), Json::String("stdio".into())),
        ("command".into(), Json::String(mx.to_string())),
        (
            "args".into(),
            Json::Array(args.iter().map(|a| Json::String(a.clone())).collect()),
        ),
    ])
}

pub(crate) fn unharnessed_setup(ctx: &HarnessCtx) -> Result<McpSetup, String> {
    let file = ctx.dir.join(".unharnessed").join("settings.json");
    let args = identity_args(ctx.root, ctx.worker, ctx.parent, ctx.socket);
    let entry = unharnessed_mcp_entry(&ctx.mx(), &args);
    let path = merge_mcp_server(&file, false, entry)?;
    Ok(McpSetup {
        args: vec![],
        files: vec![path],
    })
}
